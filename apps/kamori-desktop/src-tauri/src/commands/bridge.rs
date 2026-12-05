//! Local bridge lifecycle and sync commands.
use crate::{
    models::{DavCollectionEndpoint, DavConnectionInfo, LocalServerStatus},
    state::DesktopState,
};
use crypto_core_lib::local_bridge_runner::{LocalBridgeConfig, LocalBridgeRunner, SpaceSyncReport};
use std::collections::BTreeMap;
use tauri::State;
use tokio::time::{Duration, MissedTickBehavior};
use tracing::warn;

use super::auth::reconcile_device_and_spaces;
use super::common::{
    ensure_parent_dir, load_or_create_sqlite_key, load_refresh_token_secure,
    rotate_dav_credentials as rotate_dav_credentials_secure, store_refresh_token_secure,
    to_ui_error, with_sqlite_key,
};

/// Keeps the tokens of the live runner for the next start. One that was retired
/// meanwhile belongs to a session that may have ended, so its tokens are left alone.
async fn sync_runtime_tokens(
    state: &DesktopState,
    runner: &LocalBridgeRunner,
) -> Result<(), String> {
    // Held to the end: a sign-out takes the runner first and erases the tokens then.
    let bridge = state.bridge.lock().await;
    match bridge.as_ref() {
        Some(live) if live.same_instance(runner) => store_runner_tokens(state, runner).await,
        _ => Ok(()),
    }
}

/// The caller holds `state.bridge`.
async fn store_runner_tokens(
    state: &DesktopState,
    runner: &LocalBridgeRunner,
) -> Result<(), String> {
    let Some(refresh_token) = runner.current_refresh_token().await else {
        return Ok(());
    };
    state
        .set_access_token(Some(runner.current_access_token().await))
        .await;
    let cloud_base_url = state.cloud_base_url().await;
    store_refresh_token_secure(&cloud_base_url, &refresh_token)?;
    state.set_refresh_token(Some(refresh_token)).await;
    Ok(())
}

async fn stop_sync_task(state: &DesktopState) {
    if let Some(handle) = state.sync_task.lock().await.take() {
        handle.abort();
        let _ = handle.await;
    }
}

/// Takes the live runner away, if there is one, and waits until nothing of it sends any
/// more. This comes before every change of the stored credentials. The local listener
/// still runs, and the caller stops it.
pub(super) async fn retire_bridge(
    state: &DesktopState,
    bridge: &mut Option<LocalBridgeRunner>,
) -> Option<LocalBridgeRunner> {
    let runner = bridge.take();
    if let Some(runner) = &runner {
        runner.stop_sending().await;
    }
    stop_sync_task(state).await;
    runner
}

/// Keeps a bridge from being started with the session that is ending. The caller holds
/// `state.bridge`.
pub(super) async fn forget_tokens(state: &DesktopState) {
    state.set_access_token(None).await;
    state.set_refresh_token(None).await;
}

/// Stops the bridge of a session that goes on.
async fn stop_bridge(state: &DesktopState) -> Result<(), String> {
    let mut bridge = state.bridge.lock().await;
    let Some(runner) = retire_bridge(state, &mut bridge).await else {
        return Ok(());
    };
    let stored = store_runner_tokens(state, &runner).await;
    drop(bridge);
    runner.stop().await.map_err(to_ui_error)?;
    stored
}

async fn sync_once_with_reconciliation(
    state: &DesktopState,
    runner: &LocalBridgeRunner,
) -> Result<u64, String> {
    let result = async {
        reconcile_device_and_spaces(state, runner).await?;
        Ok::<_, String>(runner.sync_spaces().await)
    }
    .await;
    // Rotation persistence is independent from application-request success.
    // A refresh response may have been committed before a later request failed.
    let token_result = sync_runtime_tokens(state, runner).await;
    let applied = record_sync_reports(state, &result?).await;
    token_result?;
    applied
}

/// Counts what was applied in every space. Fails with the reason of the first space
/// that stopped, if there is one.
async fn record_sync_reports(
    state: &DesktopState,
    reports: &BTreeMap<uuid::Uuid, SpaceSyncReport>,
) -> Result<u64, String> {
    let applied_by_space = reports
        .iter()
        .map(|(space_id, report)| (*space_id, report.applied))
        .collect::<BTreeMap<_, _>>();
    state.record_sync_results(&applied_by_space).await;
    let mut first_stop = None;
    for (space_id, report) in reports {
        if let Some(stop) = &report.stopped {
            warn!(%space_id, reason = ?stop.reason, message = %stop.message, "space sync stopped");
            first_stop.get_or_insert_with(|| stop.message.clone());
        }
    }
    match first_stop {
        Some(message) => Err(message),
        None => Ok(applied_by_space
            .values()
            .copied()
            .fold(0_u64, u64::saturating_add)),
    }
}

pub(super) async fn start_sync_task(state: &DesktopState, runner: LocalBridgeRunner) {
    stop_sync_task(state).await;
    let task_state = state.clone();
    let handle = tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(60));
        interval.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            interval.tick().await;
            if let Err(error) = sync_once_with_reconciliation(&task_state, &runner).await {
                warn!(?error, "desktop background sync failed");
            }
        }
    });
    *state.sync_task.lock().await = Some(handle);
}

/// Starts the local bridge server on localhost:8181.
#[tauri::command]
pub async fn start_local_server(
    state: State<'_, DesktopState>,
) -> Result<LocalServerStatus, String> {
    let mut bridge = state.bridge.lock().await;
    if let Some(runner) = bridge.as_ref()
        && runner.is_running().await
    {
        return Ok(LocalServerStatus {
            running: true,
            bind_addr: runner.bind_addr().to_string(),
        });
    }

    if let Some(runner) = retire_bridge(state.inner(), &mut bridge).await {
        store_runner_tokens(state.inner(), &runner).await?;
    }

    let cloud_base_url = state.cloud_base_url().await;
    let sqlite_path = state.sqlite_cache_path().await;
    ensure_parent_dir(&sqlite_path)?;
    let sqlite_key = load_or_create_sqlite_key(&sqlite_path)?;
    let access_token = state.require_access_token().await.map_err(to_ui_error)?;
    let refresh_token = match state.refresh_token().await {
        some @ Some(_) => some,
        None => {
            let loaded = load_refresh_token_secure(&cloud_base_url)?;
            if let Some(token) = loaded.clone() {
                state.set_refresh_token(Some(token)).await;
            }
            loaded
        }
    };

    let mut config = LocalBridgeConfig::new(sqlite_path, cloud_base_url, access_token);
    if let Some(refresh_token) = refresh_token {
        config = config.with_refresh_token(refresh_token);
    }
    let identity = state
        .device_identity
        .read()
        .await
        .clone()
        .ok_or_else(|| "sign in again to approve this desktop device".to_string())?;
    let (dav_username, dav_password) = state
        .dav_credentials
        .read()
        .await
        .clone()
        .ok_or_else(|| "dedicated DAV credentials are unavailable".to_string())?;
    config = config
        .with_device_identity(identity)
        .with_dav_credentials(dav_username, dav_password);
    let runner =
        LocalBridgeRunner::new(with_sqlite_key(config, sqlite_key)).map_err(to_ui_error)?;

    for collection in state.collections.read().await.values() {
        runner
            .register_collection_key_epoch_from(
                collection.id.clone(),
                collection.key_epoch,
                collection.cmk,
                collection.sync_start_seq,
            )
            .await
            .map_err(to_ui_error)?;
    }

    runner.start().await.map_err(to_ui_error)?;
    if let Err(error) = store_runner_tokens(state.inner(), &runner).await {
        runner.stop_sending().await;
        let _ = runner.stop().await;
        return Err(error);
    }
    *bridge = Some(runner.clone());
    start_sync_task(state.inner(), runner.clone()).await;

    Ok(LocalServerStatus {
        running: true,
        bind_addr: runner.bind_addr().to_string(),
    })
}

/// Stops the local bridge server if it is running.
#[tauri::command]
pub async fn stop_local_server(
    state: State<'_, DesktopState>,
) -> Result<LocalServerStatus, String> {
    stop_bridge(state.inner()).await?;

    Ok(LocalServerStatus {
        running: false,
        bind_addr: "127.0.0.1:8181".to_string(),
    })
}

/// Returns current local server status.
#[tauri::command]
pub async fn local_server_status(
    state: State<'_, DesktopState>,
) -> Result<LocalServerStatus, String> {
    let runner = state.bridge.lock().await.clone();
    if let Some(runner) = runner.as_ref() {
        sync_runtime_tokens(state.inner(), runner).await?;
    }

    Ok(LocalServerStatus {
        running: match runner {
            Some(runner) => runner.is_running().await,
            None => false,
        },
        bind_addr: "127.0.0.1:8181".to_string(),
    })
}

#[tauri::command]
pub async fn dav_connection_info(
    state: State<'_, DesktopState>,
) -> Result<DavConnectionInfo, String> {
    state.require_access_token().await.map_err(to_ui_error)?;
    let (username, password) = state
        .dav_credentials
        .read()
        .await
        .clone()
        .ok_or_else(|| "dedicated DAV credentials are unavailable".to_string())?;
    let mut collections = state
        .collections
        .read()
        .await
        .values()
        .map(|collection| DavCollectionEndpoint {
            collection_id: collection.id.clone(),
            name: collection.name.clone(),
            calendar_url: format!("http://127.0.0.1:8181/caldav/{}/", collection.id),
            address_book_url: format!("http://127.0.0.1:8181/carddav/{}/", collection.id),
        })
        .collect::<Vec<_>>();
    collections.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(DavConnectionInfo {
        bind_addr: "127.0.0.1:8181".to_string(),
        username,
        password,
        collections,
    })
}

#[tauri::command]
pub async fn rotate_dav_credentials(
    state: State<'_, DesktopState>,
) -> Result<DavConnectionInfo, String> {
    if let Some(runner) = state.bridge.lock().await.clone()
        && runner.is_running().await
    {
        return Err("stop the local bridge before rotating its credentials".to_string());
    }
    let username = state
        .username()
        .await
        .ok_or_else(|| "sign in again before rotating DAV credentials".to_string())?;
    let cloud_base_url = state.cloud_base_url().await;
    let credentials = rotate_dav_credentials_secure(&cloud_base_url, &username)?;
    *state.dav_credentials.write().await = Some(credentials);
    dav_connection_info(state).await
}

/// Runs one synchronization cycle from cloud events into local cache.
#[tauri::command]
pub async fn sync_now(state: State<'_, DesktopState>) -> Result<u64, String> {
    let runner = state
        .bridge
        .lock()
        .await
        .clone()
        .ok_or_else(|| "local server is not running".to_string())?;
    if !runner.is_running().await {
        return Err("local server is not running".to_string());
    }

    sync_once_with_reconciliation(state.inner(), &runner).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{CollectionRecord, FIXED_SQLITE_CACHE_PATH};
    use crypto_core_lib::local_bridge_runner::{SyncStop, SyncStopReason};

    /// `sync_now` and the status command keep a handle of the runner, and may come back
    /// to the tokens only after the user has signed out.
    #[tokio::test]
    async fn retired_bridge_does_not_bring_its_tokens_back() {
        let path = std::env::temp_dir().join(format!("desktop-{}.sqlite3", uuid::Uuid::new_v4()));
        let config = LocalBridgeConfig::new(path.clone(), "http://127.0.0.1:9", "A0")
            .with_sqlite_key([7; 32])
            .with_refresh_token("T0");
        let runner = LocalBridgeRunner::new(config).unwrap();
        let state = DesktopState::new("http://127.0.0.1:9", FIXED_SQLITE_CACHE_PATH);
        *state.bridge.lock().await = Some(runner.clone());
        *state.sync_task.lock().await = Some(tokio::spawn(std::future::pending()));

        let retired = retire_bridge(&state, &mut *state.bridge.lock().await).await;
        assert!(retired.unwrap().same_instance(&runner));
        assert!(state.sync_task.lock().await.is_none());
        let error = runner.cloud_get_msgpack("/spaces").await.unwrap_err();
        assert_eq!(error.to_string(), "the session is being replaced");

        sync_runtime_tokens(&state, &runner).await.unwrap();
        assert!(state.refresh_token().await.is_none());
        assert!(state.require_access_token().await.is_err());
        drop(runner);
        std::fs::remove_file(path).unwrap();
    }

    #[tokio::test]
    async fn stopped_space_is_reported_and_the_others_are_counted() {
        let state = DesktopState::new("https://api.kamori.app", FIXED_SQLITE_CACHE_PATH);
        let [healthy, stopped, also_stopped] = [3, 1, 2].map(uuid::Uuid::from_u128);
        for id in [healthy, stopped, also_stopped] {
            state
                .upsert_collection(CollectionRecord {
                    id: id.to_string(),
                    name: id.to_string(),
                    cmk: [0_u8; 32],
                    key_epoch: 1,
                    sync_start_seq: 0,
                    synced_items: 0,
                })
                .await;
        }
        let report = |applied, message: Option<&str>| SpaceSyncReport {
            applied,
            stopped: message.map(|message| SyncStop {
                reason: SyncStopReason::Unavailable,
                message: message.into(),
            }),
            ..SpaceSyncReport::default()
        };
        let mut reports = BTreeMap::from([
            (healthy, report(4, None)),
            (stopped, report(2, Some("first"))),
            (also_stopped, report(0, Some("second"))),
        ]);
        let result = record_sync_reports(&state, &reports).await;
        assert_eq!(result.unwrap_err(), "first");
        // What was received before the stop is stored and will not be counted again.
        for (id, expected) in [(healthy, 4), (stopped, 2), (also_stopped, 0)] {
            let collections = state.list_collections().await;
            let found = collections.iter().find(|one| one.id == id.to_string());
            assert_eq!(found.unwrap().synced_items, expected);
        }

        reports.retain(|id, _| *id == healthy);
        assert_eq!(record_sync_reports(&state, &reports).await, Ok(4));
    }
}
