//! Session and dashboard commands.
use tauri::State;
use zeroize::Zeroize;

use crate::{
    models::{DashboardSnapshot, LogoutResult, SetAsideView, UiError},
    state::DesktopState,
};

use super::bridge::{forget_tokens, retire_bridge};
use super::common::{
    clear_refresh_token_secure, clear_session_username_secure, keep_cache_key_aside,
    load_refresh_token_secure, revoke_refresh_session, stored_cache_key, to_ui_error,
};
use crypto_core_lib::local_bridge_runner::reset_unreadable_cache;

/// Returns a dashboard snapshot used by SPA cards.
#[tauri::command]
pub async fn dashboard_snapshot(
    state: State<'_, DesktopState>,
) -> Result<DashboardSnapshot, String> {
    Ok(state.snapshot().await)
}

/// Sets aside a local cache that cannot be opened, after the user confirmed it.
/// Nothing is deleted: the files and the old key keep the returned suffix.
#[tauri::command]
pub async fn reset_local_cache(state: State<'_, DesktopState>) -> Result<SetAsideView, UiError> {
    reset_cache(state.inner()).await
}

/// Only the window that holds the instance lock, only while nobody is signed in, and only
/// a cache that the stored key does not open (or that has no key: the keychain said so).
pub(super) async fn reset_cache(state: &DesktopState) -> Result<SetAsideView, UiError> {
    state.require_single_instance()?;
    let changes = &state.session_changes;
    changes.reset_cache(set_cache_aside(state)).await
}

/// The caller has the turn in `state.session_changes`.
async fn set_cache_aside(state: &DesktopState) -> Result<SetAsideView, UiError> {
    // Held to the end: no runner starts meanwhile.
    let bridge = state.bridge.lock().await;
    if bridge.is_some()
        || state.access_token.read().await.is_some()
        || state.refresh_token().await.is_some()
        || state.username().await.is_some()
    {
        return Err(UiError::new(
            "signed_in",
            "sign out before setting the local cache aside",
        ));
    }
    let key = stored_cache_key(state)?;
    let path = state.cache_path().to_path_buf();
    let refused = |error: String| UiError::new("reset_refused", error);
    let aside = tokio::task::spawn_blocking(move || reset_unreadable_cache(&path, key))
        .await
        .map_err(|error| refused(error.to_string()))?
        .map_err(|error| refused(format!("{error:#}")))?;
    // Without a main file the core moves nothing, and `-wal` or `-shm` alone would make
    // the cache unreadable again at the next start.
    set_leftovers_aside(state.cache_path(), &aside.suffix).map_err(refused)?;
    if let Some(key) = key
        && set_aside_files_exist(state.cache_path(), &aside.suffix)
    {
        keep_cache_key_aside(state.cache_key_account(), &aside.suffix, &key)?;
    }
    drop(bridge);
    Ok(SetAsideView {
        suffix: aside.suffix,
    })
}

/// Renames `-wal` and `-shm` with `suffix` when the main file is gone. Nothing is
/// deleted, and an existing target stops it.
fn set_leftovers_aside(path: &std::path::Path, suffix: &str) -> Result<(), String> {
    let look = |file: &std::path::Path| {
        file.try_exists()
            .map_err(|error| format!("look for {}: {error}", file.display()))
    };
    if look(path)? {
        return Ok(());
    }
    for ending in ["-wal", "-shm"] {
        let mut from = path.as_os_str().to_owned();
        from.push(ending);
        let from = std::path::PathBuf::from(from);
        if !look(&from)? {
            continue;
        }
        let mut to = from.clone().into_os_string();
        to.push(suffix);
        let to = std::path::PathBuf::from(to);
        if look(&to)? {
            return Err(format!("{} already exists", to.display()));
        }
        std::fs::rename(&from, &to)
            .map_err(|error| format!("set {} aside: {error}", from.display()))?;
    }
    Ok(())
}

/// A cache without files moves nothing, and its key stays. When in doubt, the key is
/// kept under the suffix as well.
fn set_aside_files_exist(path: &std::path::Path, suffix: &str) -> bool {
    ["", "-wal", "-shm"].iter().any(|ending| {
        let mut file = path.as_os_str().to_owned();
        file.push(ending);
        file.push(suffix);
        std::fs::symlink_metadata(std::path::PathBuf::from(file)).map_or_else(
            |error| error.kind() != std::io::ErrorKind::NotFound,
            |_| true,
        )
    })
}

/// Clears active session and stops local server.
#[tauri::command]
pub async fn logout(state: State<'_, DesktopState>) -> Result<LogoutResult, UiError> {
    sign_out(state.inner()).await
}

pub(super) async fn sign_out(state: &DesktopState) -> Result<LogoutResult, UiError> {
    // The session in the keychain belongs to the window that holds the instance lock.
    state.require_single_instance()?;
    let changes = &state.session_changes;
    Ok(changes.sign_out(end_session(state)).await?)
}

/// The caller has the turn in `state.session_changes`, until everything is erased.
async fn end_session(state: &DesktopState) -> Result<LogoutResult, String> {
    let cloud_base_url = state.cloud_base_url().await;
    let mut bridge = state.bridge.lock().await;
    let retired = retire_bridge(state, &mut bridge).await;
    // The server ends only the session of exactly this token, and the runner may have
    // replaced the one that was stored last.
    let refresh_token = match &retired {
        Some(runner) => runner.current_refresh_token().await,
        None => state.refresh_token().await,
    };
    // A restore that was given up may not have got as far as the state.
    let refresh_token =
        refresh_token.or_else(|| load_refresh_token_secure(&cloud_base_url).ok().flatten());
    forget_tokens(state).await;
    drop(bridge);
    let server_result = match refresh_token.as_deref() {
        Some(refresh_token) => revoke_refresh_session(&cloud_base_url, refresh_token).await,
        None => Ok(false),
    };

    let mut local_warnings = Vec::new();
    if let Some(runner) = retired {
        if let Err(error) = runner.clear_persisted_credentials().await {
            local_warnings.push(format!(
                "Encrypted cached credentials could not be removed: {}",
                to_ui_error(error)
            ));
        }
        if let Err(error) = runner.stop().await {
            local_warnings.push(format!(
                "The local DAV bridge could not be stopped cleanly: {}",
                to_ui_error(error)
            ));
        }
    }
    let keychain_warning = clear_refresh_token_secure(&cloud_base_url).err();
    let username_keychain_warning = clear_session_username_secure(&cloud_base_url).err();
    state.set_username(None).await;
    let mut collections = state.collections.write().await;
    for (_, mut collection) in collections.drain() {
        collection.name.zeroize();
        collection.cmk.zeroize();
    }
    drop(collections);
    if let Some(mut identity) = state.device_identity.write().await.take() {
        identity.signing_private_key.zeroize();
    }
    if let Some((mut username, mut password)) = state.dav_credentials.write().await.take() {
        username.zeroize();
        password.zeroize();
    }
    if let Some(mut pending) = state.pending_totp_login.lock().await.take() {
        pending.username.zeroize();
        pending.continuation_token.zeroize();
        pending.export_key.zeroize();
    }
    *state.pending_browser_login.lock().await = None;
    let (server_session_revoked, server_warning) = match server_result {
        Ok(revoked) => (revoked, None),
        Err(error) => (
            false,
            Some(format!(
                "Local data was locked, but the server session could not be revoked: {error}"
            )),
        ),
    };
    let mut warnings = local_warnings;
    if let Some(server) = server_warning {
        warnings.push(server);
    }
    if let Some(keychain) = keychain_warning {
        warnings.push(format!(
            "Signed out, but the refresh token could not be removed from the keychain: {keychain}"
        ));
    }
    if let Some(keychain) = username_keychain_warning {
        warnings.push(format!(
            "Signed out, but session metadata could not be removed from the keychain: {keychain}"
        ));
    }
    let warning = (!warnings.is_empty()).then(|| warnings.join("; "));
    Ok(LogoutResult {
        server_session_revoked,
        warning,
    })
}
