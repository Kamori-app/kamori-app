//! The runner of the session: sync for as long as the session lasts, and the local DAV
//! listener whenever the user has it on.
use crate::{
    models::{DavCollectionEndpoint, DavConnectionInfo, LocalServerStatus, LogoutResult, UiError},
    state::{CollectionRecord, DesktopState, SyncStatus, not_signed_in},
};
use crypto_core_lib::local_bridge_runner::{
    LocalBridgeConfig, LocalBridgeRunner, SpaceRecord, SpaceSyncReport,
};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use tauri::State;
use tokio::time::{Duration, MissedTickBehavior};
use tracing::{info, warn};
use uuid::Uuid;

use super::auth::reconcile_device_and_spaces;
use super::common::{
    cache_error, rotate_dav_credentials as rotate_dav_credentials_secure,
    store_refresh_token_secure, stored_cache_key, with_sqlite_key,
};
use super::session::end_session;

/// Keeps the tokens of the live runner for the next start. One that was retired
/// meanwhile belongs to a session that may have ended, so its tokens are left alone.
pub(super) async fn sync_runtime_tokens(
    state: &DesktopState,
    runner: &LocalBridgeRunner,
) -> Result<(), UiError> {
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
) -> Result<(), UiError> {
    let Some(refresh_token) = runner.current_refresh_token().await else {
        return Ok(());
    };
    // In memory first: the server and the cache have moved on, so a sign-out must find
    // this pair even if the keychain cannot be written.
    let access_token = runner.current_access_token().await;
    state
        .set_session_tokens(Some((access_token, refresh_token.clone())))
        .await;
    let cloud_base_url = state.cloud_base_url().await;
    store_refresh_token_secure(&cloud_base_url, &refresh_token)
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
    state.set_session_tokens(None).await;
}

/// The spaces of the session as the runner remembers them in the cache.
pub(super) fn space_records(collections: &HashMap<String, CollectionRecord>) -> Vec<SpaceRecord> {
    collections
        .values()
        .filter_map(|collection| {
            let Ok(space_id) = uuid::Uuid::parse_str(&collection.id) else {
                warn!(space_id = %collection.id, "skipped a space whose id is no UUID");
                return None;
            };
            Some(SpaceRecord {
                space_id,
                name: collection.name.clone(),
                key_epoch: collection.key_epoch,
                cmk: collection.cmk,
                sync_start_seq: collection.sync_start_seq,
                read_only: collection.read_only,
            })
        })
        .collect()
}

/// Where the spaces of a session that begins come from.
pub(super) enum SessionSpaces<'a> {
    /// The server listed them a moment ago, with the ids in `listed`; `state.collections`
    /// holds those that have a key.
    Listed(&'a BTreeSet<Uuid>),
    /// The cache remembers them: a restore uses them before it asks the server.
    Remembered,
}

/// Builds the runner of a session that has just begun or been restored. It stays until
/// the sign-out: sync runs from now on, and the DAV listener starts only if the user
/// had it on.
///
/// The caller has the turn in `state.session_changes` and has set the device identity
/// and the DAV credentials of the session, and with [`SessionSpaces::Listed`] its
/// spaces. Once the runner is in `state.bridge` nothing fails any more.
///
/// An empty `access_token` is refreshed by the first request: a restore without a
/// network keeps its session and works from the cache.
pub(super) async fn begin_session_runner(
    state: &DesktopState,
    access_token: &str,
    refresh_token: &str,
    spaces: SessionSpaces<'_>,
) -> Result<(), UiError> {
    let base = state.cloud_base_url().await;
    // The cache was opened with it a moment ago; a new one is never made here.
    let key = stored_cache_key(state)?
        .ok_or_else(|| UiError::new("keychain_unavailable", "the cache key is gone"))?;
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
    let config = LocalBridgeConfig::new(state.cache_path(), base, access_token)
        .with_refresh_token(refresh_token)
        .with_bind_addr(state.dav_bind_addr())
        .with_device_identity(identity)
        .with_dav_credentials(dav_username, dav_password);
    let runner = LocalBridgeRunner::new(with_sqlite_key(config, key)).map_err(cache_error)?;
    // Every space the runner knows is remembered with its role: the DAV bridge treats a
    // space it never remembered as writable.
    let ask_for_spaces_first = match spaces {
        SessionSpaces::Listed(listed) => {
            let spaces = space_records(&*state.collections.read().await);
            runner.remember_spaces(spaces).await.map_err(cache_error)?;
            runner
                .hold_edits_of_missing_spaces(listed)
                .await
                .map_err(cache_error)?;
            // The spaces were fetched a moment ago.
            false
        }
        SessionSpaces::Remembered => {
            let remembered = runner.remembered_spaces().await.map_err(cache_error)?;
            for space in &remembered {
                runner
                    .register_collection_key_epoch_from(
                        space.space_id.to_string(),
                        space.key_epoch,
                        space.cmk,
                        space.sync_start_seq,
                    )
                    .await
                    .map_err(cache_error)?;
            }
            *state.collections.write().await = remembered
                .iter()
                .map(|space| {
                    let record = collection_record(space);
                    (record.id.clone(), record)
                })
                .collect();
            true
        }
    };

    let mut bridge = state.bridge.lock().await;
    // A sign-in replaces the session before; its runner is gone already.
    if let Some(earlier) = retire_bridge(state, &mut bridge).await {
        let _ = earlier.stop().await;
    }
    *bridge = Some(runner.clone());
    // Before the first cycle, which may replace them.
    let refresh_token = runner
        .current_refresh_token()
        .await
        .unwrap_or_else(|| refresh_token.to_string());
    let tokens = (runner.current_access_token().await, refresh_token);
    state.set_session_tokens(Some(tokens)).await;
    *state.sync_status() = SyncStatus::default();
    start_sync_task(state, runner.clone(), ask_for_spaces_first).await;
    // Still held: a sign-out waits, and finds the listener to stop.
    match runner.dav_enabled().await {
        Ok(false) => {}
        Ok(true) => {
            if let Err(error) = runner.start().await {
                warn!(error = %format!("{error:#}"), "the DAV listener that was on could not start again");
            }
        }
        Err(error) => {
            warn!(error = %format!("{error:#}"), "whether the DAV listener was on cannot be read");
        }
    }
    Ok(())
}

/// A space the cache remembers, as the session keeps it in memory.
fn collection_record(space: &SpaceRecord) -> CollectionRecord {
    CollectionRecord {
        id: space.space_id.to_string(),
        name: space.name.clone(),
        cmk: space.cmk,
        key_epoch: space.key_epoch,
        sync_start_seq: space.sync_start_seq,
        synced_items: 0,
        read_only: space.read_only,
    }
}

/// One sync cycle: the spaces of the account (when `ask_for_spaces`) and then their
/// changes, both ways. The changes are synced also when the spaces could not be updated:
/// every space then stores why it stopped. A failure of the update is reported first.
///
/// A cycle that finds the session ended hands the sign-out to a task of its own.
async fn sync_cycle(
    state: &DesktopState,
    runner: &LocalBridgeRunner,
    ask_for_spaces: bool,
) -> Result<u64, UiError> {
    let updated = match ask_for_spaces {
        true => reconcile_device_and_spaces(state, runner).await,
        false => Ok(()),
    };
    let reports = match &updated {
        Err(error) if error.code == SESSION_ENDED => BTreeMap::new(),
        _ => runner.sync_spaces().await,
    };
    // Rotation persistence is independent from application-request success.
    // A refresh response may have been committed before a later request failed.
    let token_result = sync_runtime_tokens(state, runner).await;
    let synced = record_sync_reports(state, &reports).await;
    let result = updated
        .and(synced)
        .and_then(|applied| token_result.map(|()| applied));
    record_cycle(state, &result);
    if result
        .as_ref()
        .is_err_and(|error| error.code == SESSION_ENDED)
    {
        hand_off_sign_out(state, runner);
    }
    result
}

/// The code of a session that the server has ended. Only it signs the session out.
const SESSION_ENDED: &str = "session_ended";

/// The server has ended the session of `runner`. The sign-out runs in a task of its own,
/// because it stops the sync task, which may be the caller. A sign-out or a newer session
/// that took the place of `runner` meanwhile is left alone, so the session ends once.
fn hand_off_sign_out(state: &DesktopState, runner: &LocalBridgeRunner) {
    let (state, ended) = (state.clone(), runner.clone());
    tokio::spawn(async move {
        let changes = state.session_changes.clone();
        changes
            .sign_out_ended(async {
                let live = state.bridge.lock().await.clone();
                if !live.is_some_and(|live| live.same_instance(&ended)) {
                    return;
                }
                info!("the server ended the session: signing out");
                match end_session(&state).await {
                    Ok(LogoutResult {
                        warning: Some(warning),
                        ..
                    }) => warn!(%warning, "the ended session was signed out"),
                    Ok(_) => {}
                    Err(error) => warn!(%error, "the ended session could not be signed out"),
                }
            })
            .await;
    });
}

/// Logs the outcome of a cycle only when it differs from the one before, and keeps it
/// for the window.
fn record_cycle(state: &DesktopState, result: &Result<u64, UiError>) {
    let problem = result.as_ref().err();
    let mut status = state.sync_status();
    if status.problem.as_deref() != problem.map(|error| error.code.as_str()) {
        match problem {
            Some(error) => {
                warn!(code = %error.code, detail = %error.message, "desktop sync failed")
            }
            None => info!("desktop sync recovered"),
        }
    }
    status.problem = problem.map(|error| error.code.clone());
}

/// Counts what was applied in every space. Fails with the reason of the first space
/// that stopped, if there is one. A space is logged only when its reason changes.
async fn record_sync_reports(
    state: &DesktopState,
    reports: &BTreeMap<uuid::Uuid, SpaceSyncReport>,
) -> Result<u64, UiError> {
    let applied_by_space = reports
        .iter()
        .map(|(space_id, report)| (*space_id, report.applied))
        .collect::<BTreeMap<_, _>>();
    state.record_sync_results(&applied_by_space).await;
    let mut first_stop = None;
    let mut status = state.sync_status();
    status
        .stops
        .retain(|space_id, _| reports.contains_key(space_id));
    for (space_id, report) in reports {
        let before = match &report.stopped {
            Some(stop) => status.stops.insert(*space_id, stop.reason),
            None => status.stops.remove(space_id),
        };
        match &report.stopped {
            Some(stop) if before != Some(stop.reason) => {
                warn!(%space_id, reason = stop.reason.code(), detail = %stop.message, "space sync stopped");
            }
            None if before.is_some() => info!(%space_id, "space sync resumed"),
            _ => {}
        }
        if let Some(stop) = &report.stopped {
            first_stop.get_or_insert_with(|| UiError::new(stop.reason.code(), &stop.message));
        }
    }
    drop(status);
    match first_stop {
        Some(stop) => Err(stop),
        None => Ok(applied_by_space
            .values()
            .copied()
            .fold(0_u64, u64::saturating_add)),
    }
}

/// Syncs every minute, from now on, until the runner is retired or the server ends the
/// session. The first cycle asks for the spaces only if `ask_for_spaces_first`; a sign-in
/// has fetched them a moment ago.
pub(super) async fn start_sync_task(
    state: &DesktopState,
    runner: LocalBridgeRunner,
    ask_for_spaces_first: bool,
) {
    stop_sync_task(state).await;
    let task_state = state.clone();
    let handle = tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(60));
        interval.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut ask_for_spaces = ask_for_spaces_first;
        loop {
            interval.tick().await;
            let synced = sync_cycle(&task_state, &runner, ask_for_spaces).await;
            // The cycle has handed the sign-out over, which stops this task.
            if synced.is_err_and(|error| error.code == SESSION_ENDED) {
                return;
            }
            ask_for_spaces = true;
        }
    });
    *state.sync_task.lock().await = Some(handle);
}

/// Starts the local DAV listener on localhost:8181 and keeps it on across restarts.
#[tauri::command]
pub async fn start_local_server(
    state: State<'_, DesktopState>,
) -> Result<LocalServerStatus, UiError> {
    start_listener(state.inner()).await
}

pub(super) async fn start_listener(state: &DesktopState) -> Result<LocalServerStatus, UiError> {
    // Held to the end: a sign-out waits, and finds the listener to stop.
    let bridge = state.bridge.lock().await;
    let runner = bridge.as_ref().ok_or_else(not_signed_in)?;
    runner.start().await.map_err(UiError::from)?;
    if let Err(error) = runner.set_dav_enabled(true).await {
        let _ = runner.stop().await;
        return Err(cache_error(error));
    }
    Ok(state.listener_status(Some(runner)).await)
}

/// Stops the local DAV listener, also for the next starts. Sync goes on.
#[tauri::command]
pub async fn stop_local_server(
    state: State<'_, DesktopState>,
) -> Result<LocalServerStatus, UiError> {
    stop_listener(state.inner()).await
}

pub(super) async fn stop_listener(state: &DesktopState) -> Result<LocalServerStatus, UiError> {
    let bridge = state.bridge.lock().await;
    if let Some(runner) = bridge.as_ref() {
        runner.stop().await.map_err(UiError::from)?;
        runner.set_dav_enabled(false).await.map_err(cache_error)?;
    }
    Ok(state.listener_status(bridge.as_ref()).await)
}

/// Returns current local server status.
#[tauri::command]
pub async fn local_server_status(
    state: State<'_, DesktopState>,
) -> Result<LocalServerStatus, UiError> {
    let runner = state.bridge.lock().await.clone();
    if let Some(runner) = runner.as_ref() {
        sync_runtime_tokens(state.inner(), runner).await?;
    }
    Ok(state.listener_status(runner.as_ref()).await)
}

#[tauri::command]
pub async fn dav_connection_info(
    state: State<'_, DesktopState>,
) -> Result<DavConnectionInfo, UiError> {
    connection_info(state.inner()).await
}

pub(super) async fn connection_info(state: &DesktopState) -> Result<DavConnectionInfo, UiError> {
    state.require_runner().await?;
    let (username, password) = state
        .dav_credentials
        .read()
        .await
        .clone()
        .ok_or_else(|| "dedicated DAV credentials are unavailable".to_string())?;
    let address = state.dav_bind_addr();
    let mut collections = state
        .collections
        .read()
        .await
        .values()
        .map(|collection| DavCollectionEndpoint {
            collection_id: collection.id.clone(),
            name: collection.name.clone(),
            calendar_url: format!("http://{address}/caldav/{}/", collection.id),
            address_book_url: format!("http://{address}/carddav/{}/", collection.id),
        })
        .collect::<Vec<_>>();
    collections.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(DavConnectionInfo {
        bind_addr: address.to_string(),
        username,
        password,
        collections,
    })
}

/// Replaces the DAV password. A running listener refuses the old one at once.
#[tauri::command]
pub async fn rotate_dav_credentials(
    state: State<'_, DesktopState>,
) -> Result<DavConnectionInfo, UiError> {
    rotate_dav(state.inner()).await
}

pub(super) async fn rotate_dav(state: &DesktopState) -> Result<DavConnectionInfo, UiError> {
    // Held to the end: the runner that gets the new password is the one of the session.
    let bridge = state.bridge.lock().await;
    let runner = bridge.as_ref().ok_or_else(not_signed_in)?;
    let username = state.username().await.ok_or_else(not_signed_in)?;
    let cloud_base_url = state.cloud_base_url().await;
    let (dav_username, dav_password) = rotate_dav_credentials_secure(&cloud_base_url, &username)?;
    runner.set_dav_credentials(dav_username.clone(), dav_password.clone());
    *state.dav_credentials.write().await = Some((dav_username, dav_password));
    drop(bridge);
    connection_info(state).await
}

/// Runs one sync cycle now. It needs the session, not the DAV listener.
#[tauri::command]
pub async fn sync_now(state: State<'_, DesktopState>) -> Result<u64, UiError> {
    run_sync(state.inner()).await
}

pub(super) async fn run_sync(state: &DesktopState) -> Result<u64, UiError> {
    let runner = state.require_runner().await?;
    sync_cycle(state, &runner, true).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::CollectionRecord;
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
        let state = DesktopState::for_tests("http://127.0.0.1:9");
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
        let state = DesktopState::for_tests("https://api.kamori.app");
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
                    read_only: false,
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
        let error = record_sync_reports(&state, &reports).await.unwrap_err();
        assert_eq!(error, UiError::new("unavailable", "first"));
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
