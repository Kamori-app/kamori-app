//! Authentication IPC commands for desktop bridge.
use crate::{
    models::{
        BrowserLoginPollResponse, BrowserLoginStartResponse, OpaqueSigninFinishResponse,
        OpaqueSigninStartResponse, UiError,
    },
    state::{
        CollectionRecord, DesktopState, PendingBrowserLogin, PendingTotpLogin, SIGN_IN_CANCELLED,
        SignInAttempt, sign_in_cancelled,
    },
};
use crypto_core_lib::{
    CryptoEngine, EncryptedDeviceBootstrap, EncryptedGroupKey, account_keys,
    local_bridge_runner::{CloudError, LocalBridgeRunner, send_checked},
    secret_vault,
};
use opaque_ke::{ClientLogin, ClientLoginFinishParameters, CredentialResponse};
use rand_core::OsRng;
use tauri::State;
use tracing::warn;
use uuid::Uuid;
use zeroize::Zeroizing;

use super::bridge::{begin_session_runner, forget_tokens, retire_bridge, space_records};
use super::common::{
    BrowserLoginPollRequest, BrowserLoginStartRequest, DesktopDeviceSecrets, DesktopOpaqueSuite,
    MSGPACK_CONTENT_TYPE, OpaqueSigninFinishRequest, OpaqueSigninStartRequest, SigninTotpRequest,
    cache_error, cache_key, check_cache, clear_refresh_token_secure, clear_session_username_secure,
    decode_msgpack, decode_msgpack_bytes, encode_msgpack, endpoint, load_account_master_key_secure,
    load_or_create_dav_credentials, load_or_create_device_secrets, load_refresh_credential_secure,
    load_session_username_secure, revoke_refresh_session, send_sign_in,
    store_account_master_key_secure, store_refresh_credential_secure, store_refresh_token_secure,
    store_session_username_secure, to_ui_error, wrap_recovery_space_key,
};

#[derive(serde::Serialize)]
struct RegisterDeviceRequest {
    enrollment_token: String,
    device_id: Uuid,
    #[serde(with = "serde_bytes")]
    signing_public_key: Vec<u8>,
    #[serde(with = "serde_bytes")]
    hpke_public_key: Vec<u8>,
    #[serde(with = "serde_bytes")]
    encrypted_name: Vec<u8>,
    platform: &'static str,
}

#[derive(serde::Serialize)]
struct RefreshRequest {
    refresh_token: Option<String>,
    rotation_request_id: Uuid,
}

#[derive(Debug, serde::Deserialize)]
struct RefreshResponse {
    access_token: String,
    username: String,
    refresh_token: Option<String>,
}

#[derive(Clone, serde::Deserialize, serde::Serialize)]
struct DeviceKeyPackage {
    device_id: Uuid,
    key_epoch: u32,
    #[serde(with = "serde_bytes")]
    encrypted_key_package: Vec<u8>,
}

#[derive(Clone, serde::Deserialize, serde::Serialize)]
struct SpaceSummary {
    space_id: Uuid,
    /// `owner`, `editor` or `reader`. Anything else, or nothing, can only read.
    #[serde(default)]
    role: String,
    key_epoch: u32,
    history_start_seq: u64,
    current_state_start_seq: u64,
    #[serde(with = "serde_bytes")]
    encrypted_metadata: Vec<u8>,
    device_key_packages: Vec<DeviceKeyPackage>,
}

#[derive(serde::Deserialize, serde::Serialize)]
struct ListSpacesResponse {
    spaces: Vec<SpaceSummary>,
}

#[derive(serde::Deserialize, serde::Serialize)]
struct RecoverySpaceKeyPackage {
    space_id: Uuid,
    key_epoch: u32,
    #[serde(with = "serde_bytes")]
    encrypted_key_package: Vec<u8>,
}

#[derive(serde::Deserialize, serde::Serialize)]
struct ListRecoveryKeyPackagesResponse {
    packages: Vec<RecoverySpaceKeyPackage>,
}

#[derive(serde::Deserialize)]
struct SpaceMetadata {
    name: Option<String>,
}

#[derive(serde::Serialize)]
struct PutRecoveryKeyPackageRequest {
    key_epoch: u32,
    #[serde(with = "serde_bytes")]
    encrypted_key_package: Vec<u8>,
}

#[derive(serde::Serialize)]
struct PutDeviceKeyPackageRequest {
    package: PutDeviceKeyPackage,
}

#[derive(serde::Serialize)]
struct PutDeviceKeyPackage {
    device_id: Uuid,
    key_epoch: u32,
    #[serde(with = "serde_bytes")]
    encrypted_key_package: Vec<u8>,
}

struct DesktopOpaqueLogin {
    issued: Issued<OpaqueSigninFinishResponse>,
    export_key: Vec<u8>,
}

/// A session the server has issued and this window has not stored. Dropped without
/// [`Self::keep`], it is revoked in the background: a sign-in that is given up leaves no
/// session at the server.
struct IssuedSession {
    http: reqwest::Client,
    base: String,
    refresh_token: Option<Zeroizing<String>>,
}

impl IssuedSession {
    fn new(http: reqwest::Client, base: impl Into<String>, refresh_token: Option<&str>) -> Self {
        let refresh_token = refresh_token
            .filter(|token| !token.trim().is_empty())
            .map(|token| Zeroizing::new(token.to_string()));
        Self {
            http,
            base: base.into(),
            refresh_token,
        }
    }

    fn refresh_token(&self) -> Option<&str> {
        self.refresh_token.as_deref().map(String::as_str)
    }

    /// The session is stored: from here on a sign-out revokes it.
    fn keep(mut self) {
        self.refresh_token = None;
    }

    /// Revokes the session now, and tells whether the server knew it.
    async fn revoke(mut self) -> Result<bool, UiError> {
        match self.refresh_token.take() {
            Some(token) => revoke_refresh_session(&self.http, &self.base, &token).await,
            None => Ok(false),
        }
    }
}

impl Drop for IssuedSession {
    fn drop(&mut self) {
        let Some(token) = self.refresh_token.take() else {
            return;
        };
        let (http, base) = (self.http.clone(), std::mem::take(&mut self.base));
        let revoke = async move {
            if let Err(error) = revoke_refresh_session(&http, &base, &token).await {
                warn!(%error, "a session that no sign-in stored could not be revoked");
            }
        };
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => drop(runtime.spawn(revoke)),
            Err(_) => drop(tauri::async_runtime::spawn(revoke)),
        }
    }
}

/// An answer that may issue a session.
trait IssuesSession {
    fn issued_refresh_token(&self) -> Option<&str>;
}

impl IssuesSession for OpaqueSigninFinishResponse {
    fn issued_refresh_token(&self) -> Option<&str> {
        self.refresh_token.as_deref()
    }
}

impl IssuesSession for BrowserLoginPollResponse {
    fn issued_refresh_token(&self) -> Option<&str> {
        self.refresh_token.as_deref()
    }
}

/// An answer, and the session it issued.
struct Issued<T> {
    answer: T,
    session: IssuedSession,
}

/// Sends a request that issues a session, and reads its answer, in a task of its own.
/// If `attempt` ends first, this returns at once; the task still waits for the answer or
/// the timeout, and revokes the session in it, which nobody stores any more.
async fn request_session<T>(
    state: &DesktopState,
    attempt: &SignInAttempt,
    base: &str,
    request: reqwest::RequestBuilder,
) -> Result<Issued<T>, UiError>
where
    T: serde::de::DeserializeOwned + IssuesSession + Send + 'static,
{
    let (http, base) = (state.http().clone(), base.to_string());
    let (answered, answer) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let issued = async {
            let answer: T = decode_msgpack(send_sign_in(request).await?).await?;
            let session = IssuedSession::new(http, base, answer.issued_refresh_token());
            Ok::<_, UiError>(Issued { answer, session })
        };
        // When nobody waits any more, the session is dropped here, and so revoked. An
        // answer already sent is dropped with the channel, and revoked as well.
        let _ = answered.send(issued.await);
    });
    attempt
        .unless_ended(async {
            answer
                .await
                .map_err(|_| UiError::from("the request for a session ended without an answer"))?
        })
        .await
}

/// The failure of a sign-in after the server issued its session, which is revoked
/// first. The code stays that of the failure.
async fn revoke_incomplete(issued: IssuedSession, error: UiError) -> UiError {
    match issued.revoke().await {
        Ok(_) => error,
        Err(cleanup) => UiError::new(
            error.code,
            format!(
                "{}; the incomplete server session could not be revoked: {}",
                error.message, cleanup.message
            ),
        ),
    }
}

async fn execute_opaque_login_round(
    state: &DesktopState,
    attempt: &SignInAttempt,
    base: &str,
    username: &str,
    password: &str,
    totp_code: Option<String>,
) -> Result<DesktopOpaqueLogin, UiError> {
    let http = state.http();
    let mut rng = OsRng;
    let start = ClientLogin::<DesktopOpaqueSuite>::start(&mut rng, password.as_bytes())
        .map_err(|e| format!("opaque client start failed: {e:?}"))?;

    let signin_start_request = OpaqueSigninStartRequest {
        username: username.to_string(),
        opaque_start_request: start.message.serialize().to_vec(),
    };
    let signin_start_body = encode_msgpack(&signin_start_request)?;
    let signin_start_response: OpaqueSigninStartResponse = attempt
        .unless_ended(async {
            let response = send_sign_in(
                http.post(endpoint(base, "/auth/signin/start"))
                    .header(reqwest::header::CONTENT_TYPE, MSGPACK_CONTENT_TYPE)
                    .header(reqwest::header::ACCEPT, MSGPACK_CONTENT_TYPE)
                    .body(signin_start_body),
            )
            .await?;
            decode_msgpack(response).await
        })
        .await?;

    let credential_response = CredentialResponse::<DesktopOpaqueSuite>::deserialize(
        &signin_start_response.opaque_server_message,
    )
    .map_err(|e| format!("opaque server response decode failed: {e:?}"))?;

    let finish = start
        .state
        .finish(
            &mut rng,
            password.as_bytes(),
            credential_response,
            ClientLoginFinishParameters::default(),
        )
        .map_err(|e| format!("opaque client finish failed: {e:?}"))?;

    let signin_finish_request = OpaqueSigninFinishRequest {
        username: username.to_string(),
        opaque_flow_id: signin_start_response.opaque_flow_id,
        opaque_finish_request: finish.message.serialize().to_vec(),
        totp_code,
    };
    let signin_finish_body = encode_msgpack(&signin_finish_request)?;
    let issued = request_session(
        state,
        attempt,
        base,
        http.post(endpoint(base, "/auth/signin/finish"))
            .header(reqwest::header::CONTENT_TYPE, MSGPACK_CONTENT_TYPE)
            .header(reqwest::header::ACCEPT, MSGPACK_CONTENT_TYPE)
            .body(signin_finish_body),
    )
    .await?;

    Ok(DesktopOpaqueLogin {
        issued,
        export_key: finish.export_key.as_slice().to_vec(),
    })
}

async fn execute_totp_continuation(
    state: &DesktopState,
    attempt: &SignInAttempt,
    base: &str,
    continuation_token: String,
    totp_code: String,
) -> Result<Issued<OpaqueSigninFinishResponse>, UiError> {
    let body = encode_msgpack(&SigninTotpRequest {
        continuation_token,
        totp_code,
    })?;
    request_session(
        state,
        attempt,
        base,
        state
            .http()
            .post(endpoint(base, "/auth/signin/totp"))
            .header(reqwest::header::CONTENT_TYPE, MSGPACK_CONTENT_TYPE)
            .header(reqwest::header::ACCEPT, MSGPACK_CONTENT_TYPE)
            .body(body),
    )
    .await
}

/// Failures carry `CloudError` in the chain on both paths, so callers can tell a
/// refusal of the server from a temporary failure.
async fn authenticated_get_msgpack<T: serde::de::DeserializeOwned>(
    runner: Option<&LocalBridgeRunner>,
    http: &reqwest::Client,
    base: &str,
    access_token: &str,
    path: &str,
) -> anyhow::Result<T> {
    if let Some(runner) = runner {
        return decode_msgpack_bytes(&runner.cloud_get_msgpack(path).await?).map_err(not_an_answer);
    }
    let response = send_checked(
        http.get(endpoint(base, path))
            .bearer_auth(access_token)
            .header(reqwest::header::ACCEPT, MSGPACK_CONTENT_TYPE),
    )
    .await?;
    decode_msgpack(response).await.map_err(not_an_answer)
}

/// What the answer of the server could not be read as, for the callers that tell a
/// refusal from a temporary failure by the `CloudError` in the chain.
fn not_an_answer(error: UiError) -> anyhow::Error {
    anyhow::Error::from(CloudError::Unavailable).context(error.message)
}

async fn authenticated_post_msgpack(
    runner: Option<&LocalBridgeRunner>,
    http: &reqwest::Client,
    base: &str,
    access_token: &str,
    path: &str,
    body: Vec<u8>,
) -> anyhow::Result<()> {
    if let Some(runner) = runner {
        runner.cloud_post_msgpack(path, body).await?;
        return Ok(());
    }
    send_checked(
        http.post(endpoint(base, path))
            .bearer_auth(access_token)
            .header(reqwest::header::CONTENT_TYPE, MSGPACK_CONTENT_TYPE)
            .header(reqwest::header::ACCEPT, MSGPACK_CONTENT_TYPE)
            .body(body),
    )
    .await?;
    Ok(())
}

async fn provision_device_and_spaces(
    state: &DesktopState,
    base: &str,
    username: &str,
    access_token: &str,
    enrollment_token: Option<&str>,
    master_key: &[u8; 32],
    runner: Option<&LocalBridgeRunner>,
) -> Result<(), UiError> {
    store_account_master_key_secure(base, username, master_key)?;
    let secrets = load_or_create_device_secrets(base, username)?;
    let encrypted_name = secret_vault::encrypt(master_key, b"Desktop").map_err(to_ui_error)?;
    if let Some(enrollment_token) = enrollment_token {
        let register_body = encode_msgpack(&RegisterDeviceRequest {
            enrollment_token: enrollment_token.to_string(),
            device_id: secrets.device_id,
            signing_public_key: secrets.signing_public_key().to_vec(),
            hpke_public_key: secrets.hpke_public_key.to_vec(),
            encrypted_name,
            platform: "desktop",
        })?;
        authenticated_post_msgpack(
            runner,
            state.http(),
            base,
            access_token,
            "/devices",
            register_body,
        )
        .await?;
    }

    let previous = state.collections.read().await.clone();
    let records = reconcile_space_records(
        state.http(),
        base,
        access_token,
        master_key,
        &secrets,
        runner,
        &previous,
    )
    .await?;
    // Keychain steps that can fail come first, so a failure leaves the old state whole.
    let dav_credentials = load_or_create_dav_credentials(base, username)?;
    store_session_username_secure(base, username)?;
    *state.collections.write().await = records;
    *state.device_identity.write().await = Some(secrets.bridge_identity());
    *state.dav_credentials.write().await = Some(dav_credentials);
    state.set_username(Some(username.to_string())).await;
    Ok(())
}

// Platform credential access stays in provisioning; this is also used by the
// restart/reconciliation regressions with synthetic authorized identities.
async fn reconcile_space_records(
    http: &reqwest::Client,
    base: &str,
    access_token: &str,
    master_key: &[u8; 32],
    secrets: &DesktopDeviceSecrets,
    runner: Option<&LocalBridgeRunner>,
    previous: &std::collections::HashMap<String, CollectionRecord>,
) -> Result<std::collections::HashMap<String, CollectionRecord>, UiError> {
    let spaces: ListSpacesResponse =
        authenticated_get_msgpack(runner, http, base, access_token, "/spaces").await?;
    let recovery_packages: ListRecoveryKeyPackagesResponse = authenticated_get_msgpack(
        runner,
        http,
        base,
        access_token,
        "/spaces/recovery-key-packages",
    )
    .await?;
    let recovery_packages = recovery_packages
        .packages
        .into_iter()
        .map(|package| {
            (
                (package.space_id, package.key_epoch),
                package.encrypted_key_package,
            )
        })
        .collect::<std::collections::HashMap<_, _>>();
    let mut records = std::collections::HashMap::new();
    for space in spaces.spaces {
        let Some((key, from_device_package)) =
            usable_space_key(&space, secrets, &recovery_packages, master_key)
        else {
            // One space without a readable package must not end the update of the others.
            let id = space.space_id.to_string();
            if let Some(record) = previous.get(&id) {
                warn!(space_id = %id, key_epoch = space.key_epoch, "kept the previous key of a space without a usable key package");
                let read_only = reads_only(&space.role);
                records.insert(
                    id,
                    CollectionRecord {
                        read_only,
                        ..record.clone()
                    },
                );
            } else {
                warn!(space_id = %id, key_epoch = space.key_epoch, "skipped a space without a usable key package");
            }
            continue;
        };
        if !from_device_package {
            let encrypted = crypto_core_lib::CryptoEngine::encrypt_group_key_for_peer(
                &key,
                &secrets.hpke_public_key,
            )
            .map_err(to_ui_error)?;
            let body = encode_msgpack(&PutDeviceKeyPackageRequest {
                package: PutDeviceKeyPackage {
                    device_id: secrets.device_id,
                    key_epoch: space.key_epoch,
                    encrypted_key_package: rmp_serde::to_vec_named(&encrypted)
                        .map_err(to_ui_error)?,
                },
            })?;
            let uploaded = authenticated_post_msgpack(
                runner,
                http,
                base,
                access_token,
                &format!("/spaces/{}/device-key-packages", space.space_id),
                body,
            )
            .await;
            tolerate_refusal(uploaded, space.space_id, "device")?;
        }
        let recovery_body = encode_msgpack(&PutRecoveryKeyPackageRequest {
            key_epoch: space.key_epoch,
            encrypted_key_package: wrap_recovery_space_key(master_key, &key)?,
        })?;
        let uploaded = authenticated_post_msgpack(
            runner,
            http,
            base,
            access_token,
            &format!("/spaces/{}/recovery-key-package", space.space_id),
            recovery_body,
        )
        .await;
        tolerate_refusal(uploaded, space.space_id, "recovery")?;
        let metadata = secret_vault::decrypt(&key, &space.encrypted_metadata)
            .ok()
            .and_then(|bytes| rmp_serde::from_slice::<SpaceMetadata>(&bytes).ok());
        records.insert(
            space.space_id.to_string(),
            CollectionRecord {
                id: space.space_id.to_string(),
                name: metadata
                    .and_then(|value| value.name)
                    .filter(|value| !value.trim().is_empty())
                    .unwrap_or_else(|| format!("Space {}", &space.space_id.to_string()[..8])),
                cmk: key,
                key_epoch: space.key_epoch,
                sync_start_seq: space.history_start_seq.max(space.current_state_start_seq),
                synced_items: 0,
                read_only: reads_only(&space.role),
            },
        );
    }
    Ok(records)
}

/// Only an owner or an editor writes; a role this version does not know only reads.
fn reads_only(role: &str) -> bool {
    !matches!(role, "owner" | "editor")
}

/// The current key of a space and whether this device's own package gave it. A
/// missing, undecodable or undecryptable package is `None`, never an error.
fn usable_space_key(
    space: &SpaceSummary,
    secrets: &DesktopDeviceSecrets,
    recovery_packages: &std::collections::HashMap<(Uuid, u32), Vec<u8>>,
    master_key: &[u8; 32],
) -> Option<([u8; 32], bool)> {
    let from_device = space
        .device_key_packages
        .iter()
        .find(|package| {
            package.device_id == secrets.device_id && package.key_epoch == space.key_epoch
        })
        .and_then(|package| {
            let encrypted: EncryptedGroupKey =
                rmp_serde::from_slice(&package.encrypted_key_package).ok()?;
            CryptoEngine::decrypt_group_key_from_peer(&encrypted, &secrets.hpke_private_key).ok()
        });
    if let Some(key) = from_device {
        return Some((key, true));
    }
    let encrypted: EncryptedGroupKey =
        rmp_serde::from_slice(recovery_packages.get(&(space.space_id, space.key_epoch))?).ok()?;
    let identity = CryptoEngine::derive_account_recovery_keypair(master_key);
    CryptoEngine::decrypt_group_key_from_peer(&encrypted, &identity.private_key)
        .ok()
        .map(|key| (key, false))
}

/// A refusal to store one key package leaves the key usable and is retried at the
/// next update; any other failure is temporary and ends the update.
fn tolerate_refusal(result: anyhow::Result<()>, space_id: Uuid, what: &str) -> Result<(), UiError> {
    match result {
        Err(error)
            if matches!(
                error.downcast_ref::<CloudError>(),
                Some(CloudError::Refused { .. })
            ) =>
        {
            warn!(%space_id, what, "the server refused to store a key package; trying again at the next update");
            Ok(())
        }
        other => other.map_err(UiError::from),
    }
}

pub(super) async fn reconcile_device_and_spaces(
    state: &DesktopState,
    runner: &LocalBridgeRunner,
) -> Result<(), UiError> {
    let base = state.cloud_base_url().await;
    let username = state
        .username()
        .await
        .ok_or_else(|| "sign in again to refresh security-space keys".to_string())?;
    let master_key = load_account_master_key_secure(&base, &username)?;
    // Held to the end, from before the spaces are asked for.
    let _update = state.space_updates.lock().await;
    let previous_ids = state
        .collections
        .read()
        .await
        .keys()
        .cloned()
        .collect::<std::collections::HashSet<_>>();
    let access_token = runner.current_access_token().await;
    provision_device_and_spaces(
        state,
        &base,
        &username,
        &access_token,
        None,
        &master_key,
        Some(runner),
    )
    .await?;
    let current = state.collections.read().await.clone();
    let current_ids = current
        .keys()
        .cloned()
        .collect::<std::collections::HashSet<_>>();
    for removed in previous_ids.difference(&current_ids) {
        let _ = runner.unregister_collection_key(removed).await;
    }
    // The server's list with the current roles; it registers the keys as well.
    runner
        .remember_spaces(space_records(&current))
        .await
        .map_err(cache_error)?;
    Ok(())
}

async fn refresh_startup_credential<P, F, Fut>(
    store: &crypto_core_lib::local_bridge_runner::RefreshCredentialStore,
    keychain: (String, Uuid),
    username: &str,
    persist: P,
    send: F,
) -> Result<Option<RefreshResponse>, UiError>
where
    P: FnOnce(&str, Uuid) -> Result<(), UiError>,
    F: FnOnce(RefreshRequest) -> Fut,
    Fut: std::future::Future<Output = Result<Option<RefreshResponse>, UiError>>,
{
    let token = store
        .recover(&keychain.0)
        .map_err(cache_error)?
        .map(|(_, refresh)| refresh)
        .unwrap_or_else(|| keychain.0.clone());
    let fallback = if token == keychain.0 {
        keychain.1
    } else {
        Uuid::new_v4()
    };
    let rotation_request_id = store
        .begin_with_fallback(&token, fallback)
        .map_err(cache_error)?;
    // Persist the selected generation before rotating it again. A crash after
    // cache commit must always leave a keychain anchor at its immediate parent.
    persist(&token, rotation_request_id)?;
    let Some(response) = send(RefreshRequest {
        refresh_token: Some(token.clone()),
        rotation_request_id,
    })
    .await?
    else {
        return Ok(None);
    };
    if response.username.trim() != username {
        return Err("refresh response account does not match stored account"
            .to_string()
            .into());
    }
    let refresh = response
        .refresh_token
        .as_deref()
        .filter(|token| !token.trim().is_empty())
        .ok_or_else(|| "refresh response did not contain a refresh token".to_string())?;
    store
        .commit(&token, &response.access_token, refresh)
        .map_err(cache_error)?;
    Ok(Some(response))
}

/// Restores a keychain-backed desktop session after process restart.
#[tauri::command]
pub async fn restore_session(state: State<'_, DesktopState>) -> Result<bool, UiError> {
    restore(state.inner()).await
}

async fn restore(state: &DesktopState) -> Result<bool, UiError> {
    let changes = &state.session_changes;
    changes.restore(continue_session(state)).await
}

/// The caller has the turn in `state.session_changes` and may drop this at any request:
/// the keychain and the cache know the attempt before it is sent.
async fn continue_session(state: &DesktopState) -> Result<bool, UiError> {
    // Another window of Kamori has the session and the cache.
    state.require_single_instance()?;
    // A reloaded window asks again. A running bridge has the session already, and both
    // would rotate one token.
    if state.bridge.lock().await.is_some() {
        return Ok(true);
    }
    let base = state.cloud_base_url().await;
    // Before the server is asked, and with or without a session: the window explains a
    // cache that cannot be opened at start, not at the next sign-in.
    check_cache(state, &base, false)?;
    let refresh_credential = load_refresh_credential_secure(&base)?;
    let stored_username = load_session_username_secure(&base)?;
    let (Some((refresh_token, rotation_request_id)), Some(stored_username)) =
        (refresh_credential, stored_username)
    else {
        // Remove an orphan half-session so later launches are deterministic.
        clear_refresh_token_secure(&base)?;
        clear_session_username_secure(&base)?;
        return Ok(false);
    };
    // Validate account-vault provenance before adopting legacy cache state or sending refresh.
    let master_key = load_account_master_key_secure(&base, &stored_username)?;
    let sqlite_key = cache_key(state, true)?.ok_or_else(no_key)?;
    let credentials = crypto_core_lib::local_bridge_runner::RefreshCredentialStore::open(
        state.cache_path(),
        sqlite_key,
        &base,
        &refresh_token,
        &stored_username,
    )
    .map_err(cache_error)?;
    let refresh_base = &base;
    let refreshed = refresh_startup_credential(
        &credentials,
        (refresh_token, rotation_request_id),
        &stored_username,
        |token, attempt| store_refresh_credential_secure(&base, token, attempt),
        |request| async move {
            // Any 401 ends the session here: whether only one with a Kamori body does
            // is decided at the start of the app, not here.
            let response = state
                .http()
                .post(endpoint(refresh_base, "/auth/refresh"))
                .header(reqwest::header::CONTENT_TYPE, MSGPACK_CONTENT_TYPE)
                .header(reqwest::header::ACCEPT, MSGPACK_CONTENT_TYPE)
                .body(encode_msgpack(&request)?)
                .send()
                .await
                .map_err(|error| UiError::transport(&error))?;
            if response.status() == reqwest::StatusCode::UNAUTHORIZED {
                return Ok(None);
            }
            let response = response
                .error_for_status()
                .map_err(|error| UiError::transport(&error))?;
            decode_msgpack(response).await.map(Some)
        },
    )
    .await?;
    let Some(refreshed) = refreshed else {
        clear_refresh_token_secure(&base)?;
        clear_session_username_secure(&base)?;
        return Ok(false);
    };
    let rotated_refresh = refreshed
        .refresh_token
        .filter(|token| !token.trim().is_empty())
        .ok_or_else(|| "refresh response did not contain a refresh token".to_string())?;
    // Signing out finds them here if the rest is given up.
    let tokens = (refreshed.access_token.clone(), rotated_refresh.clone());
    state.set_session_tokens(Some(tokens)).await;
    let username = refreshed.username.trim().to_string();
    let provisioned = async {
        if username.is_empty() {
            return Err("refresh response did not contain an account identity"
                .to_string()
                .into());
        }
        let access_token = &refreshed.access_token;
        provision_device_and_spaces(
            state,
            &base,
            &username,
            access_token,
            None,
            &master_key,
            None,
        )
        .await?;
        store_refresh_token_secure(&base, &rotated_refresh)
    };
    if let Err(error) = provisioned.await {
        let _ = revoke_refresh_session(state.http(), &base, &rotated_refresh).await;
        let bridge = state.bridge.lock().await;
        forget_tokens(state).await;
        drop(bridge);
        clear_refresh_token_secure(&base)?;
        clear_session_username_secure(&base)?;
        return Err(error);
    }
    if let Err(error) = begin_session_runner(state, &refreshed.access_token, &rotated_refresh).await
    {
        // The session stays in the keychain for the next start; this window has none.
        let bridge = state.bridge.lock().await;
        forget_tokens(state).await;
        drop(bridge);
        return Err(error);
    }
    Ok(true)
}

fn no_key() -> UiError {
    UiError::new("keychain_unavailable", "the cache key was not created")
}

async fn persist_fresh_session(
    state: &DesktopState,
    base: &str,
    username: &str,
    access: &str,
    refresh: &str,
) -> Result<(), UiError> {
    // The bridge of the session before must not store its token over the new one.
    let retired = {
        let mut bridge = state.bridge.lock().await;
        let retired = retire_bridge(state, &mut bridge).await;
        forget_tokens(state).await;
        retired
    };
    if let Some(runner) = retired {
        runner.stop().await?;
    }
    let key = cache_key(state, true)?.ok_or_else(no_key)?;
    let credentials = crypto_core_lib::local_bridge_runner::RefreshCredentialStore::start_session(
        state.cache_path(),
        key,
        base,
        username,
        access,
        refresh,
    )
    .map_err(cache_error)?;
    store_refresh_credential_secure(
        base,
        refresh,
        credentials.begin(refresh).map_err(cache_error)?,
    )
}

/// What the server has issued to a user who just signed in.
struct NewSession<'a> {
    base: &'a str,
    username: &'a str,
    access_token: &'a str,
    refresh_token: &'a str,
    enrollment_token: &'a str,
    master_key: &'a [u8; 32],
}

/// Continues with a new session, `issued`. If that fails, the server forgets it again.
async fn sign_in(
    state: &DesktopState,
    attempt: &mut SignInAttempt,
    session: NewSession<'_>,
    issued: IssuedSession,
) -> Result<(), UiError> {
    let provision = provision_device_and_spaces(
        state,
        session.base,
        session.username,
        session.access_token,
        Some(session.enrollment_token),
        session.master_key,
        None,
    );
    let changes = &state.session_changes;
    match changes
        .sign_in(attempt, provision, adopt(state, &session))
        .await
    {
        Ok(()) => {
            issued.keep();
            Ok(())
        }
        // At once: dropped, the session is revoked in the background.
        Err(error) if error.code == SIGN_IN_CANCELLED => Err(error),
        // Without the turn: the next sign-in does not wait for this request.
        Err(error) => Err(revoke_incomplete(issued, error).await),
    }
}

async fn adopt(state: &DesktopState, session: &NewSession<'_>) -> Result<(), UiError> {
    let (access, refresh) = (session.access_token, session.refresh_token);
    persist_fresh_session(state, session.base, session.username, access, refresh).await?;
    if let Err(error) = begin_session_runner(state, access, refresh).await {
        // The caller revokes the session at the server, so nothing of it stays here.
        let _ = clear_refresh_token_secure(session.base);
        let _ = clear_session_username_secure(session.base);
        return Err(error);
    }
    let tokens = (access.to_string(), refresh.to_string());
    state.set_session_tokens(Some(tokens)).await;
    Ok(())
}

/// Executes password login with OPAQUE under the hood.
///
/// UI only provides `username`, `password`, and optional `totp_code`.
#[tauri::command]
pub async fn password_login(
    state: State<'_, DesktopState>,
    username: String,
    password: String,
    totp_code: Option<String>,
) -> Result<OpaqueSigninFinishResponse, UiError> {
    password_sign_in(state.inner(), username, password, totp_code).await
}

async fn password_sign_in(
    state: &DesktopState,
    username: String,
    password: String,
    totp_code: Option<String>,
) -> Result<OpaqueSigninFinishResponse, UiError> {
    let username = username.trim().to_string();
    if username.is_empty() {
        return Err("username is required".to_string().into());
    }
    if password.is_empty() {
        return Err("password is required".to_string().into());
    }

    // A sign-out from here on ends this sign-in.
    let mut attempt = state.session_changes.begin_sign_in();
    let base = state.cloud_base_url().await;
    // Before the first request: a cache that cannot be used must not cost a session.
    check_cache(state, &base, true)?;
    let pending = state.pending_totp_login.lock().await.clone();
    let login = if let (Some(pending), Some(code)) = (pending, totp_code.clone()) {
        if pending.username != username {
            return Err("The pending TOTP continuation belongs to another account."
                .to_string()
                .into());
        }
        let continuation = pending.continuation_token;
        let issued = execute_totp_continuation(state, &attempt, &base, continuation, code).await?;
        DesktopOpaqueLogin {
            issued,
            export_key: pending.export_key,
        }
    } else {
        execute_opaque_login_round(state, &attempt, &base, &username, &password, totp_code).await?
    };
    finish_password_login(state, &mut attempt, username, &base, login).await
}

/// What a password sign-in needs of an answer that issued a session: its refresh token,
/// the master key and the enrollment token.
fn password_session<'a>(
    response: &'a OpaqueSigninFinishResponse,
    export_key: &[u8],
    issued: &IssuedSession,
) -> Result<(Zeroizing<String>, [u8; 32], &'a str), UiError> {
    let refresh_token = issued
        .refresh_token()
        .map(|token| Zeroizing::new(token.to_string()))
        .ok_or_else(|| "missing refresh token in signin response".to_string())?;
    let master_key =
        account_keys::unwrap(export_key, &response.encrypted_master_key).map_err(to_ui_error)?;
    let enrollment_token = response
        .device_enrollment_token
        .as_deref()
        .ok_or_else(|| "missing device enrollment capability".to_string())?;
    Ok((refresh_token, master_key, enrollment_token))
}

async fn finish_password_login(
    state: &DesktopState,
    attempt: &mut SignInAttempt,
    username: String,
    base: &str,
    login: DesktopOpaqueLogin,
) -> Result<OpaqueSigninFinishResponse, UiError> {
    let Issued {
        answer: response,
        session: issued,
    } = login.issued;

    if let Some(access_token) = response.access_token.as_deref() {
        let (refresh_token, master_key, enrollment_token) =
            match password_session(&response, &login.export_key, &issued) {
                Ok(checked) => checked,
                Err(error) => return Err(revoke_incomplete(issued, error).await),
            };
        let session = NewSession {
            base,
            username: &username,
            access_token,
            refresh_token: &refresh_token,
            enrollment_token,
            master_key: &master_key,
        };
        sign_in(state, attempt, session, issued).await?;
        *state.pending_totp_login.lock().await = None;
        return Ok(response);
    }
    if let Some(continuation_token) = response.totp_continuation_token.clone() {
        // An answer that asks for the code issues no session: one it carries anyway is
        // revoked as `issued` is dropped.
        drop(issued);
        let mut pending = state.pending_totp_login.lock().await;
        // A sign-out has erased what this sign-in kept; nothing of it comes back.
        if !attempt.is_current() {
            return Err(sign_in_cancelled());
        }
        *pending = Some(PendingTotpLogin {
            username,
            continuation_token,
            export_key: login.export_key,
        });
        return Err(UiError::new(
            "totp_required",
            "TOTP is required. Enter TOTP code and press Login again.",
        ));
    }

    let error = "Password login failed.".to_string().into();
    Err(revoke_incomplete(issued, error).await)
}

/// Starts device authorization and opens the trusted web origin in the system browser.
#[tauri::command]
pub async fn browser_login_start(
    state: State<'_, DesktopState>,
) -> Result<BrowserLoginStartResponse, UiError> {
    start_browser_login(state.inner(), |url| open::that_detached(url)).await
}

async fn start_browser_login(
    state: &DesktopState,
    launch: impl FnOnce(&str) -> std::io::Result<()>,
) -> Result<BrowserLoginStartResponse, UiError> {
    // A sign-out from here on ends this sign-in: no flow of it is kept or opened.
    let attempt = state.session_changes.begin_sign_in();
    let base = state.cloud_base_url().await;
    check_cache(state, &base, true)?;
    let url = endpoint(&base, "/auth/device-authorization/start");

    let bootstrap_identity = CryptoEngine::generate_x25519_keypair();
    let request = BrowserLoginStartRequest {
        hpke_public_key: bootstrap_identity.public_key.to_vec(),
    };
    let body = encode_msgpack(&request)?;
    let response: BrowserLoginStartResponse = attempt
        .unless_ended(async {
            let response = send_sign_in(
                state
                    .http()
                    .post(url)
                    .header(reqwest::header::CONTENT_TYPE, MSGPACK_CONTENT_TYPE)
                    .header(reqwest::header::ACCEPT, MSGPACK_CONTENT_TYPE)
                    .body(body),
            )
            .await?;
            decode_msgpack(response).await
        })
        .await?;
    {
        let mut pending = state.pending_browser_login.lock().await;
        // A sign-out has erased the flows of this window; nothing of it comes back.
        if !attempt.is_current() {
            return Err(sign_in_cancelled());
        }
        *pending = Some(PendingBrowserLogin {
            flow_id: response.flow_id,
            hpke_private_key: Zeroizing::new(bootstrap_identity.private_key),
        });
    }
    launch_browser_login(state, &response.verification_uri, launch).await?;
    Ok(response)
}

async fn launch_browser_login(
    state: &DesktopState,
    verification_uri: &str,
    launch: impl FnOnce(&str) -> std::io::Result<()>,
) -> Result<(), UiError> {
    if let Err(error) = launch(verification_uri) {
        state.pending_browser_login.lock().await.take();
        return Err(to_ui_error(error).into());
    }
    Ok(())
}

/// Polls one external-browser authorization without exposing tokens to the browser URL.
#[tauri::command]
pub async fn browser_login_poll(
    state: State<'_, DesktopState>,
    flow_id: String,
    device_secret: String,
) -> Result<BrowserLoginPollResponse, UiError> {
    poll_browser_login(state.inner(), flow_id, device_secret).await
}

async fn poll_browser_login(
    state: &DesktopState,
    flow_id: String,
    device_secret: String,
) -> Result<BrowserLoginPollResponse, UiError> {
    // A sign-out from here on ends this sign-in.
    let mut attempt = state.session_changes.begin_sign_in();
    let base = state.cloud_base_url().await;
    check_cache(state, &base, true)?;
    let url = endpoint(&base, "/auth/device-authorization/token");

    let flow_id =
        Uuid::parse_str(flow_id.trim()).map_err(|error| format!("invalid flow_id: {error}"))?;
    {
        let pending = state.pending_browser_login.lock().await;
        if pending.as_ref().map(|value| value.flow_id) != Some(flow_id) {
            return Err("browser authorization does not belong to this app session"
                .to_string()
                .into());
        }
    }

    let request = BrowserLoginPollRequest {
        flow_id,
        device_secret,
    };
    let body = encode_msgpack(&request)?;
    let request = state
        .http()
        .post(url)
        .header(reqwest::header::CONTENT_TYPE, MSGPACK_CONTENT_TYPE)
        .header(reqwest::header::ACCEPT, MSGPACK_CONTENT_TYPE)
        .body(body);
    let Issued {
        answer: response,
        session: issued,
    } = request_session::<BrowserLoginPollResponse>(state, &attempt, &base, request).await?;
    // A waiting answer issues no session: one it carries anyway is revoked as `issued`
    // is dropped.
    if response.status == "pending" {
        return Ok(response);
    }
    let pending = state.pending_browser_login.lock().await.take();
    let checked = browser_session(&response, pending.as_ref(), flow_id, &issued);
    let checked = match checked {
        Ok(checked) => checked,
        Err(error) => return Err(revoke_incomplete(issued, error).await),
    };
    let session = NewSession {
        base: &base,
        username: checked.username,
        access_token: checked.access_token,
        refresh_token: &checked.refresh_token,
        enrollment_token: checked.enrollment_token,
        master_key: &checked.master_key,
    };
    sign_in(state, &mut attempt, session, issued).await?;
    Ok(response)
}

/// What a browser sign-in needs of an answer that issued a session.
struct BrowserSession<'a> {
    username: &'a str,
    access_token: &'a str,
    refresh_token: Zeroizing<String>,
    enrollment_token: &'a str,
    master_key: [u8; 32],
}

fn browser_session<'a>(
    response: &'a BrowserLoginPollResponse,
    pending: Option<&PendingBrowserLogin>,
    flow_id: Uuid,
    issued: &IssuedSession,
) -> Result<BrowserSession<'a>, UiError> {
    let pending =
        pending.ok_or_else(|| "browser authorization key is no longer available".to_string())?;
    let username = response
        .username
        .as_deref()
        .ok_or_else(|| "browser authorization returned no username".to_string())?;
    let access_token = response
        .access_token
        .as_deref()
        .ok_or_else(|| "browser authorization returned no access token".to_string())?;
    let refresh_token = issued
        .refresh_token()
        .map(|token| Zeroizing::new(token.to_string()))
        .ok_or_else(|| "browser authorization returned no refresh token".to_string())?;
    let enrollment_token = response.device_enrollment_token.as_deref().ok_or_else(|| {
        "browser authorization returned no device enrollment capability".to_string()
    })?;
    let encrypted_master_key: EncryptedDeviceBootstrap =
        rmp_serde::from_slice(&response.encrypted_master_key_package)
            .map_err(|_| "browser authorization returned an invalid encrypted key".to_string())?;
    let master_key = CryptoEngine::decrypt_device_bootstrap(
        &encrypted_master_key,
        &pending.hpke_private_key,
        flow_id,
    )
    .map_err(|error| format!("browser authorization key could not be decrypted: {error}"))?;
    Ok(BrowserSession {
        username,
        access_token,
        refresh_token,
        enrollment_token,
        master_key,
    })
}

#[cfg(test)]
mod tests {
    use super::super::{bridge::start_sync_task, session::sign_out};
    use super::*;
    use crypto_core_lib::local_bridge_runner::{LocalBridgeConfig, cloud_http_client};
    use std::io::{Read, Write};

    #[tokio::test]
    async fn failed_browser_launch_propagates_error_and_drops_pending_private_key() {
        let state = DesktopState::for_tests("https://api.kamori.app");
        *state.pending_browser_login.lock().await = Some(PendingBrowserLogin {
            flow_id: Uuid::new_v4(),
            hpke_private_key: Zeroizing::new([42; 32]),
        });
        let error = launch_browser_login(
            &state,
            "https://portal.kamori.app/device?code=synthetic",
            |url| {
                assert_eq!(url, "https://portal.kamori.app/device?code=synthetic");
                Err(std::io::Error::other("synthetic launch denied"))
            },
        )
        .await
        .unwrap_err();
        assert_eq!(error.message, "synthetic launch denied");
        assert!(state.pending_browser_login.lock().await.is_none());
    }

    #[tokio::test]
    async fn successful_browser_launch_keeps_pending_flow_for_polling() {
        let state = DesktopState::for_tests("https://api.kamori.app");
        let flow_id = Uuid::new_v4();
        *state.pending_browser_login.lock().await = Some(PendingBrowserLogin {
            flow_id,
            hpke_private_key: Zeroizing::new([42; 32]),
        });
        launch_browser_login(
            &state,
            "https://portal.kamori.app/device?code=synthetic",
            |url| {
                assert_eq!(url, "https://portal.kamori.app/device?code=synthetic");
                Ok(())
            },
        )
        .await
        .unwrap();
        let pending = state.pending_browser_login.lock().await;
        assert_eq!(pending.as_ref().unwrap().flow_id, flow_id);
        assert_eq!(
            pending.as_ref().unwrap().hpke_private_key.as_ref(),
            &[42; 32]
        );
    }

    #[tokio::test]
    async fn nonempty_cloud_spaces_decode_in_direct_and_runner_paths() {
        let space_id = Uuid::new_v4();
        let device_id = Uuid::new_v4();
        let bytes = encode_msgpack(&ListSpacesResponse {
            spaces: vec![SpaceSummary {
                space_id,
                role: "owner".into(),
                key_epoch: 3,
                history_start_seq: 11,
                current_state_start_seq: 12,
                encrypted_metadata: vec![0, 128, 255],
                device_key_packages: vec![DeviceKeyPackage {
                    device_id,
                    key_epoch: 3,
                    encrypted_key_package: vec![255, 0, 129],
                }],
            }],
        })
        .unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buffer = [0; 4096];
                let count = stream.read(&mut buffer).unwrap();
                assert!(String::from_utf8_lossy(&buffer[..count]).contains("/spaces"));
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/msgpack\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", bytes.len()).unwrap();
                stream.write_all(&bytes).unwrap();
            }
        });
        let path =
            std::env::temp_dir().join(format!("kamori-desktop-decode-{}.sqlite3", Uuid::new_v4()));
        let runner =
            LocalBridgeRunner::new(LocalBridgeConfig::new(&path, &base, "access")).unwrap();
        let http = cloud_http_client().unwrap();
        for transport in [None, Some(&runner)] {
            let response: ListSpacesResponse =
                authenticated_get_msgpack(transport, &http, &base, "access", "/spaces")
                    .await
                    .expect("cloud UUID strings and MessagePack binary fields");
            assert_eq!(response.spaces[0].space_id, space_id);
            assert_eq!(
                response.spaces[0].device_key_packages[0].device_id,
                device_id
            );
            assert_eq!(
                response.spaces[0].device_key_packages[0].encrypted_key_package,
                [255, 0, 129]
            );
            assert_eq!(response.spaces[0].encrypted_metadata, [0, 128, 255]);
        }
        server.join().unwrap();
        drop(runner);
        let _ = std::fs::remove_file(path);
    }
    fn credential_store(
        path: &std::path::Path,
        token: &str,
    ) -> crypto_core_lib::local_bridge_runner::RefreshCredentialStore {
        crypto_core_lib::local_bridge_runner::RefreshCredentialStore::open(
            path,
            [9; 32],
            "http://127.0.0.1:9",
            token,
            "alice",
        )
        .unwrap()
    }

    #[tokio::test]
    async fn startup_refresh_preserves_exact_retry_and_unrelated_sessions_at_crash_boundaries() {
        for stage in ["response-lost", "cache-committed", "keychain-current"] {
            let path =
                std::env::temp_dir().join(format!("kamori-startup-{}.sqlite3", Uuid::new_v4()));
            let store = credential_store(&path, "T0");
            let runtime_attempt = store.begin("T0").unwrap();
            if stage != "response-lost" {
                store.commit("T0", "A1", "T1").unwrap();
            }
            let keychain = (
                if stage == "keychain-current" {
                    "T1"
                } else {
                    "T0"
                }
                .to_string(),
                Uuid::new_v4(),
            );
            drop(store); // process restart, OS credential can still be stale
            let store = credential_store(&path, &keychain.0);
            let mut unrelated_session_active = true;
            let mut replacement_active = true;
            let response = refresh_startup_credential(
                &store,
                keychain,
                "alice",
                |token, attempt| {
                    let expected = if stage == "response-lost" { "T0" } else { "T1" };
                    assert_eq!(token, expected);
                    assert_eq!(store.begin(token).unwrap(), attempt);
                    Ok(())
                },
                |request| {
                    let exact_retry = request.refresh_token.as_deref() == Some("T0")
                        && request.rotation_request_id == runtime_attempt;
                    let current = request.refresh_token.as_deref() == Some("T1");
                    if !exact_retry && !current {
                        unrelated_session_active = false;
                        replacement_active = false;
                    }
                    async move {
                        if !exact_retry && !current {
                            return Err("refresh_token_reuse".to_string().into());
                        }
                        Ok(Some(RefreshResponse {
                            access_token: "A2".into(),
                            username: "alice".into(),
                            refresh_token: Some(if exact_retry { "T1" } else { "T2" }.into()),
                        }))
                    }
                },
            )
            .await;
            assert!(
                response.is_ok(),
                "{stage}: startup must recover runtime credentials: {:?}",
                response.err()
            );
            assert!(
                replacement_active && unrelated_session_active,
                "{stage}: session reuse must never revoke account sessions"
            );
            drop(store);
            let _ = std::fs::remove_file(path);
        }
    }

    fn read_request(stream: &mut std::net::TcpStream) -> (String, Vec<u8>) {
        let mut bytes = Vec::new();
        let mut buffer = [0; 4096];
        loop {
            let n = stream.read(&mut buffer).unwrap();
            assert_ne!(n, 0);
            bytes.extend_from_slice(&buffer[..n]);
            if let Some(end) = bytes.windows(4).position(|b| b == b"\r\n\r\n") {
                let headers = String::from_utf8(bytes[..end].to_vec()).unwrap();
                let length = headers
                    .lines()
                    .find_map(|line| {
                        line.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .map(|s| s.trim().parse::<usize>().unwrap())
                    })
                    .unwrap_or(0);
                if bytes.len() >= end + 4 + length {
                    return (headers, bytes[end + 4..end + 4 + length].to_vec());
                }
            }
        }
    }

    fn respond(stream: &mut std::net::TcpStream, status: &str, body: &[u8]) {
        write!(stream, "HTTP/1.1 {status}\r\nContent-Type: application/msgpack\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).unwrap();
        stream.write_all(body).unwrap();
    }

    #[tokio::test]
    async fn runner_reconciliation_repairs_legacy_recovery_only_with_current_device_key() {
        for authorized_current_epoch in [true, false] {
            let master = [21; 32];
            let key = [33; 32];
            let identity = CryptoEngine::generate_x25519_keypair();
            let secrets = DesktopDeviceSecrets {
                device_id: Uuid::new_v4(),
                hpke_private_key: identity.private_key,
                hpke_public_key: identity.public_key,
                signing_private_key: [42; 32],
            };
            let space_id = Uuid::new_v4();
            let spaces = encode_msgpack(&ListSpacesResponse {
                spaces: vec![SpaceSummary {
                    space_id,
                    role: "owner".into(),
                    key_epoch: 2,
                    history_start_seq: 17,
                    current_state_start_seq: 23,
                    encrypted_metadata: secret_vault::encrypt(
                        &key,
                        &rmp_serde::to_vec_named(&serde_json::json!({"name":"Repaired"})).unwrap(),
                    )
                    .unwrap(),
                    device_key_packages: vec![DeviceKeyPackage {
                        device_id: secrets.device_id,
                        key_epoch: if authorized_current_epoch { 2 } else { 1 },
                        encrypted_key_package: rmp_serde::to_vec_named(
                            &CryptoEngine::encrypt_group_key_for_peer(&key, &identity.public_key)
                                .unwrap(),
                        )
                        .unwrap(),
                    }],
                }],
            })
            .unwrap();
            let legacy = secret_vault::encrypt(&master, &key).unwrap();
            let recovery = encode_msgpack(&ListRecoveryKeyPackagesResponse {
                packages: vec![RecoverySpaceKeyPackage {
                    space_id,
                    key_epoch: 2,
                    encrypted_key_package: legacy,
                }],
            })
            .unwrap();
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let server = std::thread::spawn(move || {
                let mut requests = vec![
                    ("/spaces".to_string(), spaces),
                    ("/spaces/recovery-key-packages".to_string(), recovery),
                ];
                if authorized_current_epoch {
                    requests.push((
                        format!("/spaces/{space_id}/recovery-key-package"),
                        // What the server answers: PutRecoveryKeyPackageResponse.
                        rmp_serde::to_vec_named(&serde_json::json!({"stored": true})).unwrap(),
                    ));
                }
                for (path, response) in requests {
                    let (mut stream, _) = listener.accept().unwrap();
                    let (headers, body) = read_request(&mut stream);
                    assert!(headers.lines().next().unwrap().contains(&path));
                    if !body.is_empty() {
                        #[derive(serde::Deserialize)]
                        struct Package {
                            key_epoch: u32,
                            #[serde(with = "serde_bytes")]
                            encrypted_key_package: Vec<u8>,
                        }
                        let package: Package = decode_msgpack_bytes(&body).unwrap();
                        assert_eq!(package.key_epoch, 2);
                        let encrypted: EncryptedGroupKey =
                            rmp_serde::from_slice(&package.encrypted_key_package).unwrap();
                        let recovery = CryptoEngine::derive_account_recovery_keypair(&master);
                        assert_eq!(
                            CryptoEngine::decrypt_group_key_from_peer(
                                &encrypted,
                                &recovery.private_key
                            )
                            .unwrap(),
                            key
                        );
                    }
                    respond(&mut stream, "200 OK", &response);
                }
            });
            let path =
                std::env::temp_dir().join(format!("kamori-reconcile-{}.sqlite3", Uuid::new_v4()));
            let runner =
                LocalBridgeRunner::new(LocalBridgeConfig::new(&path, &base, "access")).unwrap();
            let records = reconcile_space_records(
                &cloud_http_client().unwrap(),
                &base,
                "access",
                &master,
                &secrets,
                Some(&runner),
                &Default::default(),
            )
            .await;
            if authorized_current_epoch {
                let records = records.unwrap();
                let record = &records[&space_id.to_string()];
                assert_eq!(record.name, "Repaired");
                assert_eq!(record.cmk, key);
                assert_eq!(record.key_epoch, 2);
                assert_eq!(record.sync_start_seq, 23);
            } else {
                // The old-epoch key must not unlock the space; without a previous
                // record it is left out and the update itself succeeds.
                assert!(
                    records.unwrap().is_empty(),
                    "an old epoch device key must not repair unavailable current recovery material"
                );
            }
            server.join().unwrap();
            drop(runner);
            let _ = std::fs::remove_file(path);
        }
    }

    /// Answers every request from `answer(method, path)` until the process ends and
    /// records the request lines.
    fn route_server(
        answer: impl Fn(&str, &str) -> (&'static str, Vec<u8>) + Send + Sync + 'static,
    ) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        body_server(move |method, path, _| answer(method, path))
    }

    fn body_server(
        answer: impl Fn(&str, &str, &[u8]) -> (&'static str, Vec<u8>) + Send + Sync + 'static,
    ) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        body_server_between(answer, |_| {})
    }

    /// As [`body_server`]; `between(path)` runs after the status line and the headers of
    /// the answer are sent, before its body.
    fn body_server_between(
        answer: impl Fn(&str, &str, &[u8]) -> (&'static str, Vec<u8>) + Send + Sync + 'static,
        between: impl Fn(&str) + Send + Sync + 'static,
    ) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorded = seen.clone();
        let answer = std::sync::Arc::new(answer);
        let between = std::sync::Arc::new(between);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let (answer, recorded) = (answer.clone(), recorded.clone());
                let between = between.clone();
                std::thread::spawn(move || {
                    let (headers, body) = read_request(&mut stream);
                    let line = headers.lines().next().unwrap().to_string();
                    let mut parts = line.split(' ');
                    let (method, path) = (parts.next().unwrap(), parts.next().unwrap());
                    recorded.lock().unwrap().push(format!("{method} {path}"));
                    let (status, body) = answer(method, path, &body);
                    write!(stream, "HTTP/1.1 {status}\r\nContent-Type: application/msgpack\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).unwrap();
                    stream.flush().unwrap();
                    between(path);
                    // The client may have given up meanwhile.
                    let _ = stream.write_all(&body);
                });
            }
        });
        (base, seen)
    }

    struct Fixture {
        master: [u8; 32],
        secrets: DesktopDeviceSecrets,
    }

    impl Fixture {
        fn new() -> Self {
            let identity = CryptoEngine::generate_x25519_keypair();
            Self {
                master: [21; 32],
                secrets: DesktopDeviceSecrets {
                    device_id: Uuid::new_v4(),
                    hpke_private_key: identity.private_key,
                    hpke_public_key: identity.public_key,
                    signing_private_key: [42; 32],
                },
            }
        }

        fn device_package(&self, key: &[u8; 32], epoch: u32) -> DeviceKeyPackage {
            DeviceKeyPackage {
                device_id: self.secrets.device_id,
                key_epoch: epoch,
                encrypted_key_package: rmp_serde::to_vec_named(
                    &CryptoEngine::encrypt_group_key_for_peer(key, &self.secrets.hpke_public_key)
                        .unwrap(),
                )
                .unwrap(),
            }
        }

        fn space(
            &self,
            id: Uuid,
            epoch: u32,
            start: u64,
            key: &[u8; 32],
            package: Option<DeviceKeyPackage>,
        ) -> SpaceSummary {
            SpaceSummary {
                space_id: id,
                role: "owner".into(),
                key_epoch: epoch,
                history_start_seq: start,
                current_state_start_seq: 0,
                encrypted_metadata: secret_vault::encrypt(
                    key,
                    &rmp_serde::to_vec_named(
                        &serde_json::json!({"name": format!("Space {start}")}),
                    )
                    .unwrap(),
                )
                .unwrap(),
                device_key_packages: package.into_iter().collect(),
            }
        }

        fn damaged(&self, epoch: u32) -> DeviceKeyPackage {
            DeviceKeyPackage {
                device_id: self.secrets.device_id,
                key_epoch: epoch,
                encrypted_key_package: vec![1, 2, 3],
            }
        }

        fn recovery(&self, id: Uuid, epoch: u32, key: &[u8; 32]) -> RecoverySpaceKeyPackage {
            RecoverySpaceKeyPackage {
                space_id: id,
                key_epoch: epoch,
                encrypted_key_package: wrap_recovery_space_key(&self.master, key).unwrap(),
            }
        }
    }

    fn record(id: Uuid, name: &str, key: [u8; 32], epoch: u32, start: u64) -> CollectionRecord {
        CollectionRecord {
            id: id.to_string(),
            name: name.into(),
            cmk: key,
            key_epoch: epoch,
            sync_start_seq: start,
            synced_items: 4,
            read_only: false,
        }
    }

    /// The server's side of one update: what `/spaces` lists and how the device
    /// package upload of each space is answered (200 when absent).
    fn cloud(
        spaces: Vec<SpaceSummary>,
        recovery: Vec<RecoverySpaceKeyPackage>,
        uploads: Vec<(String, &'static str)>,
    ) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        let spaces = encode_msgpack(&ListSpacesResponse { spaces }).unwrap();
        let recovery =
            encode_msgpack(&ListRecoveryKeyPackagesResponse { packages: recovery }).unwrap();
        route_server(move |_, path| {
            if path == "/spaces" {
                return ("200 OK", spaces.clone());
            }
            if path == "/spaces/recovery-key-packages" {
                return ("200 OK", recovery.clone());
            }
            for (upload, status) in &uploads {
                if path == upload {
                    return match *status {
                        "403 Forbidden" => (
                            *status,
                            rmp_serde::to_vec_named(
                                &serde_json::json!({"code": "forbidden", "message": "m", "request_id": "r"}),
                            )
                            .unwrap(),
                        ),
                        // A captive portal's refusal is no answer of the server.
                        "403 Portal" => ("403 Forbidden", b"<html>wifi</html>".to_vec()),
                        _ => (*status, b"down".to_vec()),
                    };
                }
            }
            (
                "200 OK",
                rmp_serde::to_vec_named(&serde_json::json!({"stored": true})).unwrap(),
            )
        })
    }

    /// Runs `check` once with a runner and once with the plain client.
    async fn on_both_paths<F, Fut>(base: &str, check: F)
    where
        F: Fn(Option<LocalBridgeRunner>) -> Fut,
        Fut: std::future::Future<Output = ()>,
    {
        let path = std::env::temp_dir().join(format!("kamori-keypkg-{}.sqlite3", Uuid::new_v4()));
        check(None).await;
        check(Some(
            LocalBridgeRunner::new(LocalBridgeConfig::new(&path, base, "access")).unwrap(),
        ))
        .await;
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn one_damaged_key_package_keeps_the_other_spaces() {
        let f = Fixture::new();
        let ids = [Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4()];
        let keys = [[11; 32], [12; 32], [13; 32]];
        let (base, _) = cloud(
            vec![
                f.space(ids[0], 2, 10, &keys[0], Some(f.device_package(&keys[0], 2))),
                f.space(ids[1], 2, 50, &keys[1], Some(f.damaged(2))),
                f.space(ids[2], 2, 30, &keys[2], Some(f.device_package(&keys[2], 2))),
            ],
            Vec::new(),
            Vec::new(),
        );
        let previous = (0..3)
            .map(|i| {
                (
                    ids[i].to_string(),
                    record(ids[i], "Old", [i as u8 + 1; 32], 1, 3),
                )
            })
            .collect::<std::collections::HashMap<_, _>>();
        on_both_paths(&base, |runner| {
            let (f, previous, base) = (&f, &previous, base.clone());
            async move {
                let records = reconcile_space_records(
                    &cloud_http_client().unwrap(),
                    &base,
                    "access",
                    &f.master,
                    &f.secrets,
                    runner.as_ref(),
                    previous,
                )
                .await
                .unwrap();
                assert_eq!(records.len(), 3);
                for i in [0, 2] {
                    let record = &records[&ids[i].to_string()];
                    assert_eq!((record.key_epoch, record.cmk), (2, keys[i]));
                }
                let kept = &records[&ids[1].to_string()];
                assert_eq!(
                    (kept.key_epoch, kept.cmk, kept.sync_start_seq),
                    (1, [2; 32], 3)
                );
                assert_eq!((kept.name.as_str(), kept.synced_items), ("Old", 4));
            }
        })
        .await;
    }

    #[tokio::test]
    async fn missing_key_package_keeps_the_previous_record_or_skips_the_space() {
        let f = Fixture::new();
        let (kept, fresh, gone) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let (base, _) = cloud(
            vec![
                f.space(kept, 2, 50, &[22; 32], None),
                f.space(fresh, 1, 7, &[44; 32], None),
            ],
            Vec::new(),
            Vec::new(),
        );
        let previous = std::collections::HashMap::from([
            (kept.to_string(), record(kept, "Old", [2; 32], 1, 3)),
            (gone.to_string(), record(gone, "Gone", [3; 32], 1, 3)),
        ]);
        on_both_paths(&base, |runner| {
            let (f, previous, base) = (&f, &previous, base.clone());
            async move {
                let records = reconcile_space_records(
                    &cloud_http_client().unwrap(),
                    &base,
                    "access",
                    &f.master,
                    &f.secrets,
                    runner.as_ref(),
                    previous,
                )
                .await
                .unwrap();
                assert_eq!(records.len(), 1);
                let record = &records[&kept.to_string()];
                assert_eq!(
                    (record.key_epoch, record.cmk, record.sync_start_seq),
                    (1, [2; 32], 3)
                );
            }
        })
        .await;
    }

    #[tokio::test]
    async fn refused_key_package_upload_keeps_the_space() {
        let f = Fixture::new();
        let id = Uuid::new_v4();
        let key = [5; 32];
        let (base, seen) = cloud(
            vec![f.space(id, 1, 4, &key, None)],
            vec![f.recovery(id, 1, &key)],
            vec![(format!("/spaces/{id}/device-key-packages"), "403 Forbidden")],
        );
        let upload = format!("POST /spaces/{id}/device-key-packages");
        on_both_paths(&base, |runner| {
            let (f, base, seen, upload) = (&f, base.clone(), seen.clone(), upload.clone());
            async move {
                let before = seen
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|line| **line == upload)
                    .count();
                let records = reconcile_space_records(
                    &cloud_http_client().unwrap(),
                    &base,
                    "access",
                    &f.master,
                    &f.secrets,
                    runner.as_ref(),
                    &Default::default(),
                )
                .await
                .unwrap();
                assert_eq!(records[&id.to_string()].cmk, key);
                // The next update sends the package again.
                reconcile_space_records(
                    &cloud_http_client().unwrap(),
                    &base,
                    "access",
                    &f.master,
                    &f.secrets,
                    runner.as_ref(),
                    &Default::default(),
                )
                .await
                .unwrap();
                let after = seen
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|line| **line == upload)
                    .count();
                assert_eq!(after - before, 2);
            }
        })
        .await;
    }

    #[tokio::test]
    async fn refused_recovery_key_package_upload_keeps_the_space() {
        let f = Fixture::new();
        let id = Uuid::new_v4();
        let key = [5; 32];
        let upload = format!("/spaces/{id}/recovery-key-package");
        let (base, seen) = cloud(
            vec![f.space(id, 1, 4, &key, Some(f.device_package(&key, 1)))],
            Vec::new(),
            vec![(upload.clone(), "403 Forbidden")],
        );
        let upload = format!("POST {upload}");
        on_both_paths(&base, |runner| {
            let (f, base, seen, upload) = (&f, base.clone(), seen.clone(), upload.clone());
            async move {
                let before = seen
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|line| **line == upload)
                    .count();
                for _ in 0..2 {
                    let records = reconcile_space_records(
                        &cloud_http_client().unwrap(),
                        &base,
                        "access",
                        &f.master,
                        &f.secrets,
                        runner.as_ref(),
                        &Default::default(),
                    )
                    .await
                    .unwrap();
                    assert_eq!(records[&id.to_string()].cmk, key);
                }
                let after = seen
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|line| **line == upload)
                    .count();
                assert_eq!(after - before, 2);
            }
        })
        .await;
    }

    #[tokio::test]
    async fn temporary_key_package_failure_changes_no_keys() {
        let f = Fixture::new();
        let ids = [Uuid::new_v4(), Uuid::new_v4()];
        let new = [[11; 32], [12; 32]];
        let previous = (0..2)
            .map(|i| {
                (
                    ids[i].to_string(),
                    record(ids[i], "Old", [i as u8 + 1; 32], 1, 3),
                )
            })
            .collect::<std::collections::HashMap<_, _>>();
        for failure in ["503 Service Unavailable", "403 Portal"] {
            let (base, _) = cloud(
                vec![
                    f.space(ids[0], 2, 10, &new[0], Some(f.device_package(&new[0], 2))),
                    f.space(ids[1], 2, 20, &new[1], None),
                ],
                vec![f.recovery(ids[1], 2, &new[1])],
                vec![(format!("/spaces/{}/device-key-packages", ids[1]), failure)],
            );
            on_both_paths(&base, |runner| {
                let (f, previous, base) = (&f, &previous, base.clone());
                async move {
                    let result = reconcile_space_records(
                        &cloud_http_client().unwrap(),
                        &base,
                        "access",
                        &f.master,
                        &f.secrets,
                        runner.as_ref(),
                        previous,
                    )
                    .await;
                    // The caller replaces nothing when this is an error.
                    assert!(result.is_err(), "{failure}");
                }
            })
            .await;
        }
    }

    #[tokio::test]
    async fn runtime_dropped_refresh_response_is_exactly_retried_by_startup() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            read_request(&mut stream);
            // The real server's 401 carries a Kamori error body.
            let unauthenticated = rmp_serde::to_vec_named(
                &serde_json::json!({"code": "unauthenticated", "message": "m", "request_id": "r"}),
            )
            .unwrap();
            respond(&mut stream, "401 Unauthorized", &unauthenticated);
            let (mut stream, _) = listener.accept().unwrap();
            let (headers, body) = read_request(&mut stream);
            assert!(headers.starts_with("POST /auth/refresh "));
            #[derive(serde::Deserialize)]
            struct Attempt {
                refresh_token: String,
                rotation_request_id: Uuid,
            }
            let request: Attempt = decode_msgpack_bytes(&body).unwrap();
            assert_eq!(request.refresh_token, "T0");
            request.rotation_request_id // server consumes T0, then drops response
        });
        let path =
            std::env::temp_dir().join(format!("kamori-runtime-crash-{}.sqlite3", Uuid::new_v4()));
        let runner = LocalBridgeRunner::new(
            LocalBridgeConfig::new(&path, &base, "expired")
                .with_sqlite_key([7; 32])
                .with_refresh_token("T0"),
        )
        .unwrap();
        assert!(runner.cloud_get_msgpack("/spaces").await.is_err());
        let runtime_attempt = server.join().unwrap();
        drop(runner);
        let store = crypto_core_lib::local_bridge_runner::RefreshCredentialStore::open(
            &path, [7; 32], &base, "T0", "alice",
        )
        .unwrap();
        let stale_keychain = ("T0".into(), Uuid::new_v4());
        refresh_startup_credential(
            &store,
            stale_keychain,
            "alice",
            |_, _| Ok(()),
            |request| async move {
                assert_eq!(request.refresh_token.as_deref(), Some("T0"));
                assert_eq!(
                    request.rotation_request_id, runtime_attempt,
                    "different id would revoke all account sessions"
                );
                Ok(Some(RefreshResponse {
                    access_token: "A1".into(),
                    refresh_token: Some("T1".into()),
                    username: "alice".into(),
                }))
            },
        )
        .await
        .unwrap();
        // Crash after T1 cache commit/keychain T0: the next attempt first
        // advances the OS anchor to T1, then loses its refresh response again.
        let persisted = std::cell::RefCell::new(String::from("T0"));
        let next_attempt = std::cell::Cell::new(Uuid::nil());
        let lost = refresh_startup_credential(
            &store,
            ("T0".into(), Uuid::new_v4()),
            "alice",
            |token, _| {
                *persisted.borrow_mut() = token.to_string();
                Ok(())
            },
            |request| {
                assert_eq!(persisted.borrow().as_str(), "T1");
                assert_eq!(request.refresh_token.as_deref(), Some("T1"));
                next_attempt.set(request.rotation_request_id);
                async { Err("response lost after second rotation".into()) }
            },
        )
        .await;
        assert!(lost.is_err());
        refresh_startup_credential(
            &store,
            (persisted.into_inner(), Uuid::new_v4()),
            "alice",
            |_, _| Ok(()),
            |request| async move {
                assert_eq!(request.refresh_token.as_deref(), Some("T1"));
                assert_eq!(request.rotation_request_id, next_attempt.get());
                Ok(Some(RefreshResponse {
                    access_token: "A2".into(),
                    refresh_token: Some("T2".into()),
                    username: "alice".into(),
                }))
            },
        )
        .await
        .unwrap();
        drop(store);
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn startup_rejects_response_for_another_account_without_committing_it() {
        let path = std::env::temp_dir().join(format!("kamori-account-{}.sqlite3", Uuid::new_v4()));
        let store = credential_store(&path, "T0");
        let result = refresh_startup_credential(
            &store,
            ("T0".into(), Uuid::new_v4()),
            "alice",
            |_, _| Ok(()),
            |_| async {
                Ok(Some(RefreshResponse {
                    access_token: "bob-access".into(),
                    refresh_token: Some("bob-refresh".into()),
                    username: "bob".into(),
                }))
            },
        )
        .await;
        assert!(
            result
                .unwrap_err()
                .message
                .contains("account does not match")
        );
        assert!(store.recover("T0").unwrap().is_none());
        drop(store);
        let _ = std::fs::remove_file(path);
    }
    #[tokio::test]
    async fn startup_keychain_failure_stops_network_and_preserves_retry() {
        let path =
            std::env::temp_dir().join(format!("kamori-anchor-failure-{}.sqlite3", Uuid::new_v4()));
        let store = credential_store(&path, "T0");
        store.commit("T0", "expired-A1", "T1").unwrap();
        let result = refresh_startup_credential(
            &store,
            ("T0".into(), Uuid::new_v4()),
            "alice",
            |token, _| {
                assert_eq!(token, "T1");
                Err("fake OS storage failure".into())
            },
            |_| async { panic!("no refresh before durable keychain anchor") },
        )
        .await;
        assert_eq!(result.unwrap_err().message, "fake OS storage failure");
        assert_eq!(store.recover("T0").unwrap().unwrap().1, "T1");
        let request_id = store.begin("T1").unwrap();
        refresh_startup_credential(
            &store,
            ("T0".into(), Uuid::new_v4()),
            "alice",
            |_, _| Ok(()),
            |request| async move {
                assert_eq!(request.rotation_request_id, request_id);
                Ok(Some(RefreshResponse {
                    access_token: "A2".into(),
                    refresh_token: Some("T2".into()),
                    username: "alice".into(),
                }))
            },
        )
        .await
        .unwrap();
        drop(store);
        let _ = std::fs::remove_file(path);
    }
    #[tokio::test]
    async fn startup_keychain_only_attempt_is_durably_adopted_before_network() {
        let path =
            std::env::temp_dir().join(format!("kamori-keychain-only-{}.sqlite3", Uuid::new_v4()));
        let keychain_attempt = Uuid::new_v4();
        let store = credential_store(&path, "T0");
        let persisted = std::cell::Cell::new(false);
        let result = refresh_startup_credential(
            &store,
            ("T0".into(), keychain_attempt),
            "alice",
            |token, attempt| {
                assert_eq!(token, "T0");
                assert_eq!(attempt, keychain_attempt);
                assert_eq!(store.begin(token).unwrap(), attempt);
                persisted.set(true);
                Ok(())
            },
            |request| {
                assert!(persisted.get());
                assert_eq!(request.rotation_request_id, keychain_attempt);
                async { Err("response lost".into()) }
            },
        )
        .await;
        assert!(result.is_err());
        drop(store);
        let store = credential_store(&path, "T0");
        assert_eq!(store.begin("T0").unwrap(), keychain_attempt);
        drop(store);
        let _ = std::fs::remove_file(path);
    }
    #[tokio::test]
    async fn startup_refuses_older_than_predecessor_until_explicit_fresh_signin() {
        use crypto_core_lib::local_bridge_runner::RefreshCredentialStore;
        let path =
            std::env::temp_dir().join(format!("kamori-old-anchor-{}.sqlite3", Uuid::new_v4()));
        let base = "http://127.0.0.1:9";
        let store = credential_store(&path, "T0");
        let runner = LocalBridgeRunner::new(
            LocalBridgeConfig::new(&path, base, "A0")
                .with_sqlite_key([9; 32])
                .with_refresh_token("T0"),
        )
        .unwrap();
        runner
            .persist_rotated_credentials("T0".into(), "A1".into(), "T1".into())
            .await
            .unwrap();
        runner
            .persist_rotated_credentials("T1".into(), "A2".into(), "T2".into())
            .await
            .unwrap();
        drop(runner);
        drop(store);
        let stale = RefreshCredentialStore::open(&path, [9; 32], base, "T0", "alice");
        assert!(
            stale.is_err(),
            "production startup must stop before sending unknown old T0"
        );
        // A fresh authenticated signin explicitly establishes a new lineage,
        // even for a different account/backend using the same fixed cache path.
        let store = RefreshCredentialStore::start_session(
            &path,
            [9; 32],
            "https://new.example",
            "bob",
            "new-access",
            "new-refresh",
        )
        .unwrap();
        assert!(store.recover("T0").unwrap().is_none());
        drop(store);
        let store = RefreshCredentialStore::open(
            &path,
            [9; 32],
            "https://new.example",
            "new-refresh",
            "bob",
        )
        .unwrap();
        refresh_startup_credential(
            &store,
            ("new-refresh".into(), Uuid::new_v4()),
            "bob",
            |_, _| Ok(()),
            |request| async move {
                assert_eq!(request.refresh_token.as_deref(), Some("new-refresh"));
                Ok(Some(RefreshResponse {
                    access_token: "new-access2".into(),
                    refresh_token: Some("new-refresh2".into()),
                    username: "bob".into(),
                }))
            },
        )
        .await
        .unwrap();
        drop(store);
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn runner_reports_a_portal_answer_as_a_temporary_cloud_error() {
        use crypto_core_lib::local_bridge_runner::CloudError;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            read_request(&mut stream);
            respond(&mut stream, "200 OK", b"<html>sign in to the wifi</html>");
        });
        let path = std::env::temp_dir().join(format!("kamori-portal-{}.sqlite3", Uuid::new_v4()));
        let runner = LocalBridgeRunner::new(
            LocalBridgeConfig::new(&path, &base, "access").with_sqlite_key([7; 32]),
        )
        .unwrap();
        let error = runner.cloud_get_msgpack("/spaces").await.unwrap_err();
        assert!(matches!(
            error.downcast_ref::<CloudError>(),
            Some(CloudError::Unavailable)
        ));
        server.join().unwrap();
        drop(runner);
        let _ = std::fs::remove_file(path);
    }

    type Arrivals = tokio::sync::mpsc::UnboundedReceiver<()>;

    /// Issues the tokens `T1`, `T2` and so on. Lists the spaces created on it and those a
    /// test puts in `spaces`, and accepts every edit unless `operations_down`.
    struct SessionServer {
        base: String,
        seen: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
        revoked: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
        held: std::sync::Arc<std::sync::Mutex<Option<Held>>>,
        /// As `held`, but the status and the headers of the answer are already sent.
        withheld: std::sync::Arc<std::sync::Mutex<Option<Held>>>,
        /// Bodies a test sets for the answers to some paths.
        answers: std::sync::Arc<std::sync::Mutex<std::collections::HashMap<&'static str, Vec<u8>>>>,
        /// The OPAQUE setup and the password file of the one account that can sign in.
        opaque: std::sync::Arc<std::sync::Mutex<Option<OpaqueAccount>>>,
        spaces: std::sync::Arc<std::sync::Mutex<Vec<SpaceSummary>>>,
        operations_down: std::sync::Arc<std::sync::atomic::AtomicBool>,
    }

    type OpaqueSetup = opaque_ke::ServerSetup<DesktopOpaqueSuite>;
    /// The setup of the server and the password file of the account.
    type OpaqueAccount = (OpaqueSetup, Vec<u8>);

    /// What the server reads of `/auth/signin/start`.
    #[derive(serde::Deserialize)]
    struct SigninStartBody {
        username: String,
        #[serde(with = "serde_bytes")]
        opaque_start_request: Vec<u8>,
    }

    /// The answer of the OPAQUE server to `/auth/signin/start`.
    fn opaque_start(opaque: &OpaqueAccount, body: &[u8]) -> Vec<u8> {
        let body: SigninStartBody = decode_msgpack_bytes(body).unwrap();
        let file = opaque_ke::ServerRegistration::<DesktopOpaqueSuite>::deserialize(&opaque.1);
        let request = opaque_ke::CredentialRequest::<DesktopOpaqueSuite>::deserialize(
            &body.opaque_start_request,
        );
        let started = opaque_ke::ServerLogin::start(
            &mut OsRng,
            &opaque.0,
            Some(file.unwrap()),
            request.unwrap(),
            body.username.as_bytes(),
            opaque_ke::ServerLoginParameters::default(),
        )
        .unwrap();
        encode_msgpack(&OpaqueSigninStartResponse {
            opaque_flow_id: Uuid::new_v4(),
            opaque_server_message: started.message.serialize().to_vec(),
            next_step: "finish".into(),
        })
        .unwrap()
    }

    /// What creating a space sends, as far as the listing needs it.
    #[derive(serde::Deserialize)]
    struct CreatedSpace {
        space_id: Uuid,
        #[serde(with = "serde_bytes")]
        encrypted_metadata: Vec<u8>,
        device_key_packages: Vec<DeviceKeyPackage>,
    }

    /// The answers about spaces and edits; `None` for every other request.
    fn answer_spaces_and_edits(
        method: &str,
        path: &str,
        body: &[u8],
        spaces: &std::sync::Mutex<Vec<SpaceSummary>>,
        operations_down: bool,
        appended: &std::sync::atomic::AtomicU64,
    ) -> Option<(&'static str, Vec<u8>)> {
        let ok =
            |value: serde_json::Value| Some(("200 OK", rmp_serde::to_vec_named(&value).unwrap()));
        match (method, path) {
            ("POST", "/spaces") => {
                // Ids go as text, as `encode_msgpack` writes them.
                let mut body = rmp_serde::Deserializer::new(body).with_human_readable();
                let created = <CreatedSpace as serde::Deserialize>::deserialize(&mut body).unwrap();
                spaces.lock().unwrap().push(SpaceSummary {
                    space_id: created.space_id,
                    role: "owner".into(),
                    key_epoch: 1,
                    history_start_seq: 0,
                    current_state_start_seq: 0,
                    encrypted_metadata: created.encrypted_metadata,
                    device_key_packages: created.device_key_packages,
                });
                ok(serde_json::json!({}))
            }
            ("GET", "/spaces") => {
                let spaces = spaces.lock().unwrap().clone();
                Some((
                    "200 OK",
                    encode_msgpack(&ListSpacesResponse { spaces }).unwrap(),
                ))
            }
            ("POST", "/operations") if operations_down => {
                Some(("503 Service Unavailable", b"down".to_vec()))
            }
            ("POST", "/operations") => {
                let seq = 1 + appended.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                ok(serde_json::json!({"accepted": true, "duplicate": false, "space_seq": seq}))
            }
            ("GET", _) if path.starts_with("/operations?") => {
                let url = url::Url::parse(&format!("http://cloud{path}")).unwrap();
                let since = url
                    .query_pairs()
                    .find(|(name, _)| name == "since")
                    .map(|(_, value)| value.parse::<u64>().unwrap())
                    .unwrap();
                ok(serde_json::json!({"operations": [], "next_cursor": since}))
            }
            ("GET", _) if path.starts_with("/spaces/") && path.ends_with("/devices") => {
                ok(serde_json::json!({"devices": []}))
            }
            _ => None,
        }
    }

    /// Requests to `path` announce themselves and wait until the sender is dropped.
    #[derive(Clone)]
    struct Held {
        path: &'static str,
        arrived: tokio::sync::mpsc::UnboundedSender<()>,
        open: std::sync::Arc<std::sync::Mutex<std::sync::mpsc::Receiver<()>>>,
    }

    impl SessionServer {
        fn start() -> Self {
            let held = std::sync::Arc::new(std::sync::Mutex::new(None::<Held>));
            let withheld = std::sync::Arc::new(std::sync::Mutex::new(None::<Held>));
            let answers = std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::<
                &str,
                Vec<u8>,
            >::new()));
            let opaque = std::sync::Arc::new(std::sync::Mutex::new(None));
            let revoked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let refreshes = std::sync::atomic::AtomicU32::new(0);
            let spaces = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let operations_down = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let appended = std::sync::atomic::AtomicU64::new(0);
            let (holding, revoking) = (held.clone(), revoked.clone());
            let (listing, down) = (spaces.clone(), operations_down.clone());
            let (answering, signing_in) = (answers.clone(), opaque.clone());
            let withholding = withheld.clone();
            let between = move |path: &str| {
                let waiting = withholding.lock().unwrap().clone();
                if let Some(waiting) = waiting.filter(|waiting| waiting.path == path) {
                    let _ = waiting.arrived.send(());
                    let _ = waiting.open.lock().unwrap().recv();
                }
            };
            let answer = move |method: &str, path: &str, body: &[u8]| {
                let waiting = holding.lock().unwrap().clone();
                if let Some(waiting) = waiting.filter(|waiting| waiting.path == path) {
                    let _ = waiting.arrived.send(());
                    let _ = waiting.open.lock().unwrap().recv();
                }
                if let Some(answer) = answering.lock().unwrap().get(path) {
                    return ("200 OK", answer.clone());
                }
                if path == "/auth/signin/start"
                    && let Some(opaque) = signing_in.lock().unwrap().as_ref()
                {
                    return ("200 OK", opaque_start(opaque, body));
                }
                let down = down.load(std::sync::atomic::Ordering::SeqCst);
                if let Some(answer) =
                    answer_spaces_and_edits(method, path, body, &listing, down, &appended)
                {
                    return answer;
                }
                let answer = match path {
                    "/auth/logout" => {
                        let body: serde_json::Value = rmp_serde::from_slice(body).unwrap();
                        let token = body["refresh_token"].as_str().unwrap().to_string();
                        revoking.lock().unwrap().push(token);
                        serde_json::json!({"revoked": true})
                    }
                    "/auth/refresh" => {
                        let next = 1 + refreshes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        serde_json::json!({
                            "access_token": format!("A{next}"), "username": "alice",
                            "refresh_token": format!("T{next}"),
                        })
                    }
                    "/spaces/recovery-key-packages" => serde_json::json!({"packages": []}),
                    _ => serde_json::json!({}),
                };
                ("200 OK", rmp_serde::to_vec_named(&answer).unwrap())
            };
            let (base, seen) = body_server_between(answer, between);
            Self {
                base,
                seen,
                revoked,
                held,
                withheld,
                answers,
                opaque,
                spaces,
                operations_down,
            }
        }

        fn hold(&self, path: &'static str) -> (Arrivals, std::sync::mpsc::Sender<()>) {
            Self::wait_at(&self.held, path)
        }

        /// The answer to `path` is on its way: its status and headers are sent, and its
        /// body waits until the sender is dropped.
        fn withhold_body(&self, path: &'static str) -> (Arrivals, std::sync::mpsc::Sender<()>) {
            Self::wait_at(&self.withheld, path)
        }

        fn wait_at(
            slot: &std::sync::Mutex<Option<Held>>,
            path: &'static str,
        ) -> (Arrivals, std::sync::mpsc::Sender<()>) {
            let (arrived, arrivals) = tokio::sync::mpsc::unbounded_channel();
            let (release, open) = std::sync::mpsc::channel();
            *slot.lock().unwrap() = Some(Held {
                path,
                arrived,
                open: std::sync::Arc::new(std::sync::Mutex::new(open)),
            });
            (arrivals, release)
        }

        fn release(&self, release: std::sync::mpsc::Sender<()>) {
            *self.held.lock().unwrap() = None;
            *self.withheld.lock().unwrap() = None;
            drop(release);
        }

        fn answer(&self, path: &'static str, body: Vec<u8>) {
            self.answers.lock().unwrap().insert(path, body);
        }

        /// Registers `username` with `password`; returns the export key of OPAQUE.
        fn register(&self, username: &str, password: &str) -> Vec<u8> {
            use opaque_ke::{ClientRegistration, ClientRegistrationFinishParameters};
            let setup = OpaqueSetup::new(&mut OsRng);
            let client =
                ClientRegistration::<DesktopOpaqueSuite>::start(&mut OsRng, password.as_bytes())
                    .unwrap();
            let server = opaque_ke::ServerRegistration::<DesktopOpaqueSuite>::start(
                &setup,
                client.message,
                username.as_bytes(),
            )
            .unwrap();
            let finished = client
                .state
                .finish(
                    &mut OsRng,
                    password.as_bytes(),
                    server.message,
                    ClientRegistrationFinishParameters::default(),
                )
                .unwrap();
            let file =
                opaque_ke::ServerRegistration::<DesktopOpaqueSuite>::finish(finished.message);
            *self.opaque.lock().unwrap() = Some((setup, file.serialize().to_vec()));
            finished.export_key.to_vec()
        }

        /// Waits until the server has revoked exactly `tokens`, and a moment longer
        /// for anything more.
        async fn revokes_exactly(&self, tokens: &[&str]) {
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
            while self.revoked.lock().unwrap().len() < tokens.len()
                && tokio::time::Instant::now() < deadline
            {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            assert_eq!(*self.revoked.lock().unwrap(), tokens);
        }

        /// No token of the sign-in is kept: not in memory, not in the keychain, not in
        /// the cache.
        async fn assert_nothing_kept(&self, state: &DesktopState) {
            self.assert_signed_out(state).await;
            assert!(state.bridge.lock().await.is_none());
            let Some(key) = stored_cache_key(state).unwrap() else {
                return;
            };
            if !state.cache_path().exists() {
                return;
            }
            let store =
                RefreshCredentialStore::open(state.cache_path(), key, &self.base, "T0", "alice")
                    .unwrap();
            assert_eq!(store.recover("T0").unwrap(), None, "the cache keeps T0");
        }

        fn count(&self, path: &str) -> usize {
            let seen = self.seen.lock().unwrap();
            seen.iter().filter(|line| line.ends_with(path)).count()
        }

        /// Requests that are exactly "METHOD path".
        fn count_exactly(&self, line: &str) -> usize {
            let seen = self.seen.lock().unwrap();
            seen.iter().filter(|seen| *seen == line).count()
        }

        fn state(&self) -> DesktopState {
            DesktopState::for_tests(&self.base)
        }

        async fn sign_in(&self, state: &DesktopState, name: &str, token: &str) {
            let session = NewSession {
                base: &self.base,
                username: name,
                access_token: "A0",
                refresh_token: token,
                enrollment_token: "E0",
                master_key: &[21; 32],
            };
            sign_in_with(state, session).await.unwrap();
        }

        /// A window that has just started, with the session of an earlier one.
        async fn signed_in_before(&self) -> DesktopState {
            let state = self.state();
            self.sign_in(&state, "alice", "T0").await;
            end_the_process(&state).await;
            state
        }

        /// The next start of the app, with the cache and the keychain of `state`.
        async fn restart(&self, state: DesktopState) -> DesktopState {
            let path = state.cache_path().to_path_buf();
            let account = state.cache_key_account().to_string();
            end_the_process(&state).await;
            // The instance lock goes with the last handle of the state.
            drop(state);
            DesktopState::new(&self.base, path, account)
                .unwrap()
                .with_any_dav_port()
        }

        async fn assert_signed_out(&self, state: &DesktopState) {
            assert_eq!(state.refresh_token().await, None);
            assert!(state.require_access_token().await.is_err());
            assert_eq!(state.username().await, None);
            assert!(
                load_refresh_credential_secure(&self.base)
                    .unwrap()
                    .is_none()
            );
            assert_eq!(load_session_username_secure(&self.base).unwrap(), None);
        }
    }

    /// What the end of the process leaves: the session in the keychain and the cache,
    /// nothing in memory.
    async fn end_the_process(state: &DesktopState) {
        let retired = retire_bridge(state, &mut *state.bridge.lock().await).await;
        if let Some(runner) = retired {
            runner.stop().await.unwrap();
        }
        forget_tokens(state).await;
    }

    /// A sign-in of `session`, as the server has just issued it.
    async fn sign_in_with(state: &DesktopState, session: NewSession<'_>) -> Result<(), UiError> {
        let mut attempt = state.session_changes.begin_sign_in();
        let issued = IssuedSession::new(
            state.http().clone(),
            session.base,
            Some(session.refresh_token),
        );
        sign_in(state, &mut attempt, session, issued).await
    }

    async fn at_once<T>(future: impl Future<Output = T>) -> T {
        let limit = std::time::Duration::from_secs(1);
        tokio::time::timeout(limit, future).await.expect("too slow")
    }

    /// Gives the other task time to do what it must not do.
    async fn give_a_chance<T>(task: &mut tokio::task::JoinHandle<T>) {
        let limit = std::time::Duration::from_millis(300);
        assert!(
            tokio::time::timeout(limit, task).await.is_err(),
            "the task did not wait for the sign-out"
        );
    }

    fn signing_out(
        state: &DesktopState,
    ) -> tokio::task::JoinHandle<Result<crate::models::LogoutResult, UiError>> {
        let state = state.clone();
        tokio::spawn(async move { sign_out(&state).await })
    }

    fn restoring(state: &DesktopState) -> tokio::task::JoinHandle<Result<bool, UiError>> {
        let state = state.clone();
        tokio::spawn(async move { restore(&state).await })
    }

    #[tokio::test]
    async fn window_reloaded_during_signout_finds_no_session() {
        let server = SessionServer::start();
        let state = server.state();
        server.sign_in(&state, "alice", "T0").await;
        let (mut arrivals, release) = server.hold("/auth/logout");
        let signed_out = signing_out(&state);
        at_once(arrivals.recv()).await.unwrap();
        let mut restored = restoring(&state);
        give_a_chance(&mut restored).await;
        server.release(release);
        at_once(signed_out).await.unwrap().unwrap();
        assert!(!at_once(restored).await.unwrap().unwrap());
        assert_eq!(server.count("/auth/refresh"), 0);
        server.assert_signed_out(&state).await;
    }

    #[tokio::test]
    async fn second_signout_does_not_open_the_way_for_a_session_that_the_first_erases() {
        let server = SessionServer::start();
        let state = server.state();
        server.sign_in(&state, "alice", "T0").await;
        let (mut arrivals, release) = server.hold("/auth/logout");
        let first = signing_out(&state);
        at_once(arrivals.recv()).await.unwrap();
        let mut second = signing_out(&state);
        give_a_chance(&mut second).await;
        server.release(release);
        at_once(first).await.unwrap().unwrap();
        at_once(second).await.unwrap().unwrap();
        assert_eq!(*server.revoked.lock().unwrap(), ["T0"]);
        server.sign_in(&state, "bob", "U0").await;
        assert_eq!(state.refresh_token().await.as_deref(), Some("U0"));
    }

    #[tokio::test]
    async fn new_session_waits_until_the_old_one_is_erased() {
        let server = std::sync::Arc::new(SessionServer::start());
        let state = server.state();
        server.sign_in(&state, "alice", "T0").await;
        let (mut arrivals, release) = server.hold("/auth/logout");
        let signed_out = signing_out(&state);
        at_once(arrivals.recv()).await.unwrap();
        let mut signed_in = {
            let (server, state) = (server.clone(), state.clone());
            tokio::spawn(async move { server.sign_in(&state, "bob", "U0").await })
        };
        give_a_chance(&mut signed_in).await;
        server.release(release);
        at_once(signed_out).await.unwrap().unwrap();
        at_once(signed_in).await.unwrap();
        assert_eq!(state.refresh_token().await.as_deref(), Some("U0"));
        assert_eq!(state.username().await.as_deref(), Some("bob"));
        let stored = load_refresh_credential_secure(&server.base).unwrap();
        assert_eq!(stored.unwrap().0, "U0");
        let stored = load_session_username_secure(&server.base).unwrap();
        assert_eq!(stored.as_deref(), Some("bob"));
    }

    /// The window shows the button while it restores the session.
    #[tokio::test]
    async fn signout_does_not_wait_for_a_restore_that_hangs() {
        for (path, revoked) in [("/auth/refresh", "T0"), ("/spaces", "T1")] {
            let server = SessionServer::start();
            let state = server.signed_in_before().await;
            let (mut arrivals, release) = server.hold(path);
            let restored = restoring(&state);
            at_once(arrivals.recv()).await.unwrap();
            at_once(sign_out(&state)).await.unwrap();
            server.release(release);
            at_once(restored).await.unwrap().unwrap_err();
            // The server ends only the session of exactly this token.
            assert_eq!(*server.revoked.lock().unwrap(), [revoked], "{path}");
            server.assert_signed_out(&state).await;
        }
    }

    #[tokio::test]
    async fn newer_request_takes_the_place_of_a_restore_that_hangs() {
        for signs_in in [true, false] {
            let server = SessionServer::start();
            let state = server.signed_in_before().await;
            let (mut arrivals, release) = server.hold("/auth/refresh");
            let restored = restoring(&state);
            at_once(arrivals.recv()).await.unwrap();
            let expected = if signs_in {
                at_once(server.sign_in(&state, "bob", "U0")).await;
                server.release(release);
                "U0"
            } else {
                // The window was reloaded, and the server answers again.
                *server.held.lock().unwrap() = None;
                assert!(at_once(restore(&state)).await.unwrap());
                drop(release);
                "T1"
            };
            at_once(restored).await.unwrap().unwrap_err();
            assert_eq!(state.refresh_token().await.as_deref(), Some(expected));
            let stored = load_refresh_credential_secure(&server.base).unwrap();
            assert_eq!(stored.unwrap().0, expected);
        }
    }

    /// A sign-in that hangs while it stores its session gives up as well, at once. Its
    /// session is revoked after that.
    #[tokio::test]
    async fn signout_ends_a_signin_that_hangs() {
        let server = SessionServer::start();
        let state = server.state();
        let (mut arrivals, release) = server.hold("/devices");
        let mut signed_in = {
            let (state, base) = (state.clone(), server.base.clone());
            tokio::spawn(async move {
                let session = NewSession {
                    base: &base,
                    username: "alice",
                    access_token: "A0",
                    refresh_token: "T0",
                    enrollment_token: "E0",
                    master_key: &[21; 32],
                };
                sign_in_with(&state, session).await
            })
        };
        at_once(arrivals.recv()).await.unwrap();
        at_once(sign_out(&state)).await.unwrap();
        assert_code(at_once(&mut signed_in).await.unwrap(), "sign_in_cancelled");
        server.release(release);
        server.revokes_exactly(&["T0"]).await;
        server.assert_nothing_kept(&state).await;
    }

    // --- A sign-out ends any sign-in, and what the server issued is revoked. ---

    /// The answer to a password sign-in that issues `T0`; the master key is wrapped with
    /// `export_key`.
    fn password_answer(export_key: &[u8]) -> OpaqueSigninFinishResponse {
        OpaqueSigninFinishResponse {
            access_token: Some("A0".into()),
            refresh_token: Some("T0".into()),
            refresh_token_id: None,
            totp_verified: true,
            encrypted_master_key: account_keys::wrap(export_key, &[21; 32]).unwrap(),
            public_key_bundle: Vec::new(),
            totp_continuation_token: None,
            device_enrollment_token: Some("E0".into()),
        }
    }

    /// The answer to a browser sign-in of `flow_id` that issues `T0`.
    fn browser_answer(flow_id: Uuid, public_key: &[u8; 32]) -> BrowserLoginPollResponse {
        let package = CryptoEngine::encrypt_device_bootstrap(&[21; 32], public_key, flow_id);
        BrowserLoginPollResponse {
            status: "approved".into(),
            username: Some("alice".into()),
            access_token: Some("A0".into()),
            refresh_token: Some("T0".into()),
            refresh_token_id: None,
            device_enrollment_token: Some("E0".into()),
            encrypted_master_key_package: rmp_serde::to_vec_named(&package.unwrap()).unwrap(),
        }
    }

    /// A browser sign-in started in this window: its flow and its public key.
    async fn browser_flow(state: &DesktopState) -> (Uuid, [u8; 32]) {
        let identity = CryptoEngine::generate_x25519_keypair();
        let flow_id = Uuid::new_v4();
        *state.pending_browser_login.lock().await = Some(PendingBrowserLogin {
            flow_id,
            hpke_private_key: Zeroizing::new(identity.private_key),
        });
        (flow_id, identity.public_key)
    }

    /// A password sign-in that waits for the TOTP code.
    async fn waiting_for_totp(state: &DesktopState, export_key: &[u8]) {
        *state.pending_totp_login.lock().await = Some(PendingTotpLogin {
            username: "alice".into(),
            continuation_token: "C0".into(),
            export_key: export_key.to_vec(),
        });
    }

    /// The three requests whose answer issues a session.
    #[derive(Clone, Copy, Debug)]
    enum Issuing {
        Password,
        Totp,
        Browser,
    }

    impl Issuing {
        fn path(self) -> &'static str {
            match self {
                Self::Password => "/auth/signin/finish",
                Self::Totp => "/auth/signin/totp",
                Self::Browser => "/auth/device-authorization/token",
            }
        }
    }

    /// Starts a sign-in whose answer to `kind` issues `T0`.
    async fn signing_in_with(
        server: &SessionServer,
        state: &DesktopState,
        kind: Issuing,
    ) -> tokio::task::JoinHandle<Result<(), UiError>> {
        let state = state.clone();
        match kind {
            Issuing::Password => {
                let export_key = server.register("alice", "pw");
                let answer = encode_msgpack(&password_answer(&export_key)).unwrap();
                server.answer(kind.path(), answer);
                tokio::spawn(async move {
                    password_sign_in(&state, "alice".into(), "pw".into(), None)
                        .await
                        .map(drop)
                })
            }
            Issuing::Totp => {
                let export_key = [1; 64];
                waiting_for_totp(&state, &export_key).await;
                let answer = encode_msgpack(&password_answer(&export_key)).unwrap();
                server.answer(kind.path(), answer);
                tokio::spawn(async move {
                    let code = Some("123456".into());
                    password_sign_in(&state, "alice".into(), "pw".into(), code)
                        .await
                        .map(drop)
                })
            }
            Issuing::Browser => {
                let (flow_id, public_key) = browser_flow(&state).await;
                let answer = encode_msgpack(&browser_answer(flow_id, &public_key)).unwrap();
                server.answer(kind.path(), answer);
                tokio::spawn(async move {
                    poll_browser_login(&state, flow_id.to_string(), "secret".into())
                        .await
                        .map(drop)
                })
            }
        }
    }

    /// The request that issues the session hangs; the user signs out meanwhile.
    async fn signout_ends_a_sign_in_whose_request_hangs(kind: Issuing) {
        let server = SessionServer::start();
        let state = server.state();
        let (mut arrivals, release) = server.hold(kind.path());
        let mut signed_in = signing_in_with(&server, &state, kind).await;
        within_five_seconds("the request", arrivals.recv())
            .await
            .unwrap();

        at_once(sign_out(&state)).await.unwrap();

        assert_code(at_once(&mut signed_in).await.unwrap(), "sign_in_cancelled");
        // The server answers after all, with a session nobody adopts.
        server.release(release);
        server.revokes_exactly(&["T0"]).await;
        server.assert_nothing_kept(&state).await;
    }

    #[tokio::test]
    async fn signout_ends_a_password_signin_that_hangs() {
        signout_ends_a_sign_in_whose_request_hangs(Issuing::Password).await;
    }

    #[tokio::test]
    async fn signout_ends_a_browser_login_poll_that_hangs() {
        signout_ends_a_sign_in_whose_request_hangs(Issuing::Browser).await;
    }

    /// A browser flow that starts after the sign-out is not one the user still wants.
    #[tokio::test]
    async fn signout_ends_a_browser_login_start_that_hangs() {
        let server = SessionServer::start();
        let answer = BrowserLoginStartResponse {
            flow_id: Uuid::new_v4(),
            device_secret: "secret".into(),
            user_code: "ABCD".into(),
            verification_uri: "https://portal.kamori.app/device".into(),
            expires_in_seconds: 600,
            poll_interval_seconds: 5,
        };
        let path = "/auth/device-authorization/start";
        server.answer(path, encode_msgpack(&answer).unwrap());
        let state = server.state();
        let (mut arrivals, release) = server.hold(path);
        let mut started = {
            let state = state.clone();
            tokio::spawn(async move {
                start_browser_login(&state, |_| panic!("no browser after the sign-out")).await
            })
        };
        at_once(arrivals.recv()).await.unwrap();

        at_once(sign_out(&state)).await.unwrap();

        assert_code(at_once(&mut started).await.unwrap(), "sign_in_cancelled");
        server.release(release);
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert!(state.pending_browser_login.lock().await.is_none());
    }

    #[tokio::test]
    async fn signin_given_up_after_the_server_answered_revokes_the_session() {
        for kind in [Issuing::Password, Issuing::Totp, Issuing::Browser] {
            let server = SessionServer::start();
            let state = server.state();
            let (mut arrivals, release) = server.withhold_body(kind.path());
            let mut signed_in = signing_in_with(&server, &state, kind).await;
            // The status and the headers have arrived; the body is on its way.
            within_five_seconds("the answer", arrivals.recv())
                .await
                .unwrap();

            at_once(sign_out(&state)).await.unwrap();

            let given_up = at_once(&mut signed_in).await.unwrap();
            assert_eq!(given_up.unwrap_err().code, "sign_in_cancelled", "{kind:?}");
            server.release(release);
            server.revokes_exactly(&["T0"]).await;
            server.assert_nothing_kept(&state).await;
        }
    }

    #[tokio::test]
    async fn incomplete_browser_login_answer_revokes_the_session() {
        type Change = fn(&mut BrowserLoginPollResponse, Uuid);
        let cases: [(&str, Change, &[&str]); 5] = [
            // Nothing names the session: `/auth/logout` needs its refresh token.
            (
                "no refresh token",
                |answer, _| answer.refresh_token = None,
                &[],
            ),
            (
                "no access token",
                |answer, _| answer.access_token = None,
                &["T0"],
            ),
            (
                "no enrollment",
                |answer, _| answer.device_enrollment_token = None,
                &["T0"],
            ),
            ("no username", |answer, _| answer.username = None, &["T0"]),
            (
                "master key for another key",
                |answer, flow_id| {
                    let other = CryptoEngine::generate_x25519_keypair().public_key;
                    *answer = browser_answer(flow_id, &other);
                },
                &["T0"],
            ),
        ];
        for (case, change, revoked) in cases {
            let server = SessionServer::start();
            let state = server.state();
            let (flow_id, public_key) = browser_flow(&state).await;
            let mut answer = browser_answer(flow_id, &public_key);
            change(&mut answer, flow_id);
            server.answer(Issuing::Browser.path(), encode_msgpack(&answer).unwrap());

            let polled = poll_browser_login(&state, flow_id.to_string(), "secret".into()).await;

            assert!(polled.is_err(), "{case}");
            server.revokes_exactly(revoked).await;
            server.assert_nothing_kept(&state).await;
        }
    }

    #[tokio::test]
    async fn incomplete_password_login_answer_revokes_the_session() {
        type Change = fn(&mut OpaqueSigninFinishResponse);
        let cases: [(&str, Change, &[&str]); 4] = [
            // Nothing names the session: `/auth/logout` needs its refresh token.
            (
                "no refresh token",
                |answer| answer.refresh_token = None,
                &[],
            ),
            (
                "no enrollment",
                |answer| answer.device_enrollment_token = None,
                &["T0"],
            ),
            (
                "master key for another password",
                |answer| {
                    answer.encrypted_master_key = password_answer(&[2; 64]).encrypted_master_key;
                },
                &["T0"],
            ),
            (
                "no access token and no TOTP step",
                |answer| answer.access_token = None,
                &["T0"],
            ),
        ];
        for (case, change, revoked) in cases {
            let server = SessionServer::start();
            let state = server.state();
            let export_key = [1; 64];
            waiting_for_totp(&state, &export_key).await;
            let mut answer = password_answer(&export_key);
            change(&mut answer);
            server.answer(Issuing::Totp.path(), encode_msgpack(&answer).unwrap());

            let code = Some("123456".into());
            let signed_in = password_sign_in(&state, "alice".into(), "pw".into(), code).await;

            assert!(signed_in.is_err(), "{case}");
            server.revokes_exactly(revoked).await;
            server.assert_nothing_kept(&state).await;
        }

        // The answer to the first step, without a second factor, as well.
        let server = SessionServer::start();
        let state = server.state();
        let export_key = server.register("alice", "pw");
        let mut answer = password_answer(&export_key);
        answer.device_enrollment_token = None;
        server.answer(Issuing::Password.path(), encode_msgpack(&answer).unwrap());

        let signed_in = password_sign_in(&state, "alice".into(), "pw".into(), None).await;

        assert!(
            signed_in.is_err(),
            "the answer to {}",
            Issuing::Password.path()
        );
        server.revokes_exactly(&["T0"]).await;
        server.assert_nothing_kept(&state).await;
    }

    /// The task holds requests of the runner and wants the lock of the bridge afterwards.
    #[tokio::test]
    async fn signout_ends_the_sync_task_in_the_middle_of_a_request() {
        let server = SessionServer::start();
        let state = server.state();
        server.sign_in(&state, "alice", "T0").await;
        let config = LocalBridgeConfig::new(state.cache_path(), &server.base, "A0")
            .with_sqlite_key(cache_key(&state, true).unwrap().unwrap())
            .with_refresh_token("T0");
        let runner = LocalBridgeRunner::new(config).unwrap();
        *state.bridge.lock().await = Some(runner.clone());
        let (mut arrivals, release) = server.hold("/spaces");
        start_sync_task(&state, runner, true).await;
        at_once(arrivals.recv()).await.unwrap();
        at_once(sign_out(&state)).await.unwrap();
        server.release(release);
        assert!(state.bridge.lock().await.is_none());
        assert!(state.sync_task.lock().await.is_none());
        assert_eq!(*server.revoked.lock().unwrap(), ["T0"]);
        server.assert_signed_out(&state).await;
    }

    // --- The local cache: its key, a cache that cannot be opened, and its reset. ---

    use super::super::{
        common::{cache_key_entry, check_cache},
        session::reset_cache,
    };
    use keyring_core::{Error as KeyringError, mock};

    fn hex(key: &[u8; 32]) -> String {
        key.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    /// A real cache with `key`, closed again. The keychain is not touched.
    fn write_cache(state: &DesktopState, key: [u8; 32]) {
        std::fs::create_dir_all(state.cache_path().parent().unwrap()).unwrap();
        let config = LocalBridgeConfig::new(state.cache_path(), "http://127.0.0.1:9", "A0")
            .with_sqlite_key(key);
        drop(LocalBridgeRunner::new(config).unwrap());
    }

    fn store_key(state: &DesktopState, value: &str) {
        let entry = cache_key_entry(state.cache_key_account()).unwrap();
        entry.set_password(value).unwrap();
    }

    fn stored_key(state: &DesktopState, account_suffix: &str) -> Option<String> {
        let account = format!("{}{account_suffix}", state.cache_key_account());
        match cache_key_entry(&account).unwrap().get_password() {
            Ok(value) => Some(value),
            Err(KeyringError::NoEntry) => None,
            Err(error) => panic!("{error}"),
        }
    }

    /// The next call to the keychain entry of the cache key fails as a locked keychain does.
    fn fail_next_keychain_call(state: &DesktopState) {
        let entry = cache_key_entry(state.cache_key_account()).unwrap();
        let cred: &mock::Cred = entry.as_any().downcast_ref().unwrap();
        cred.set_error(KeyringError::NoStorageAccess(Box::new(
            std::io::Error::other("synthetic locked keychain"),
        )));
    }

    fn files_of(state: &DesktopState) -> std::collections::BTreeMap<String, Vec<u8>> {
        let folder = state.cache_path().parent().unwrap();
        std::fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap())
            .filter(|entry| entry.file_name() != "desktop.lock")
            .map(|entry| {
                let name = entry.file_name().into_string().unwrap();
                (name, std::fs::read(entry.path()).unwrap())
            })
            .collect()
    }

    fn assert_code<T: std::fmt::Debug>(result: Result<T, UiError>, code: &str) {
        let error = result.expect_err("an error");
        assert_eq!(error.code, code, "{error}");
    }

    #[tokio::test]
    async fn existing_cache_without_a_key_is_unreadable_and_no_key_is_created() {
        let (base, seen) = route_server(|_, _| ("500 Internal Server Error", Vec::new()));
        // The main file, or only what is left of it in `-wal`.
        for only_wal in [false, true] {
            let state = DesktopState::for_tests(&base);
            write_cache(&state, [7; 32]);
            if only_wal {
                let path = state.cache_path();
                std::fs::remove_file(path).unwrap();
                let mut wal = path.as_os_str().to_owned();
                wal.push("-wal");
                std::fs::write(wal, b"synthetic wal").unwrap();
            }
            let before = files_of(&state);

            assert_code(restore(&state).await, "cache_unreadable");
            assert_code(check_cache(&state, &base, true), "cache_unreadable");
            let signed_in = password_sign_in(&state, "alice".into(), "pw".into(), None).await;
            assert_code(signed_in, "cache_unreadable");

            assert_eq!(
                stored_key(&state, ""),
                None,
                "no key next to an existing cache"
            );
            assert_eq!(files_of(&state), before);
        }
        assert!(seen.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn keychain_failure_with_a_cache_offers_no_reset_and_creates_no_key() {
        // Without a key in the keychain, and with the right one.
        for key_stored in [false, true] {
            let state = DesktopState::for_tests("http://127.0.0.1:9");
            write_cache(&state, [7; 32]);
            if key_stored {
                store_key(&state, &hex(&[7; 32]));
            }
            let before = files_of(&state);

            fail_next_keychain_call(&state);
            assert_code(restore(&state).await, "keychain_unavailable");
            fail_next_keychain_call(&state);
            assert_code(
                check_cache(&state, "http://127.0.0.1:9", true),
                "keychain_unavailable",
            );
            fail_next_keychain_call(&state);
            assert_code(reset_cache(&state).await, "keychain_unavailable");

            let expected = key_stored.then(|| hex(&[7; 32]));
            assert_eq!(stored_key(&state, ""), expected);
            assert_eq!(files_of(&state), before);
        }
    }

    #[tokio::test]
    async fn malformed_key_offers_no_reset() {
        let state = DesktopState::for_tests("http://127.0.0.1:9");
        write_cache(&state, [7; 32]);
        store_key(&state, "synthetic-not-a-key");
        let before = files_of(&state);

        assert_code(restore(&state).await, "keychain_unavailable");
        assert_code(
            check_cache(&state, "http://127.0.0.1:9", true),
            "keychain_unavailable",
        );
        assert_code(reset_cache(&state).await, "keychain_unavailable");

        assert_eq!(
            stored_key(&state, "").as_deref(),
            Some("synthetic-not-a-key")
        );
        assert_eq!(files_of(&state), before);
    }

    #[tokio::test]
    async fn reset_with_a_key_present_refuses_a_readable_cache() {
        let state = DesktopState::for_tests("http://127.0.0.1:9");
        write_cache(&state, [7; 32]);
        store_key(&state, &hex(&[7; 32]));
        let before = files_of(&state);

        assert_code(reset_cache(&state).await, "reset_refused");

        assert_eq!(stored_key(&state, ""), Some(hex(&[7; 32])));
        assert_eq!(files_of(&state), before);
        check_cache(&state, "http://127.0.0.1:9", true).unwrap();
    }

    #[tokio::test]
    async fn reset_is_refused_while_signed_in() {
        let server = SessionServer::start();
        let state = server.state();
        server.sign_in(&state, "alice", "T0").await;
        let config = LocalBridgeConfig::new(state.cache_path(), &server.base, "A0")
            .with_sqlite_key(cache_key(&state, true).unwrap().unwrap())
            .with_refresh_token("T0");
        *state.bridge.lock().await = Some(LocalBridgeRunner::new(config).unwrap());
        // Even a key that does not open the cache changes nothing while signed in.
        let key = stored_key(&state, "").unwrap();
        store_key(&state, &hex(&[8; 32]));

        assert_code(reset_cache(&state).await, "signed_in");
        // Signed in without a runner as well.
        state.bridge.lock().await.take();
        assert_code(reset_cache(&state).await, "signed_in");

        assert!(state.cache_path().exists());
        let folder = std::fs::read_dir(state.cache_path().parent().unwrap()).unwrap();
        for entry in folder {
            let name = entry.unwrap().file_name().into_string().unwrap();
            assert!(!name.contains(".unreadable-"), "{name}");
        }
        assert_eq!(stored_key(&state, ""), Some(hex(&[8; 32])));
        assert_ne!(key, hex(&[8; 32]));
    }

    #[tokio::test]
    async fn second_instance_cannot_reset_the_cache() {
        let first = DesktopState::for_tests("http://127.0.0.1:9");
        write_cache(&first, [7; 32]);
        let before = files_of(&first);
        let second = DesktopState::new(
            "http://127.0.0.1:9",
            first.cache_path(),
            first.cache_key_account(),
        )
        .unwrap();

        assert_code(reset_cache(&second).await, "already_running");
        assert_code(restore(&second).await, "already_running");
        assert_code(
            check_cache(&second, "http://127.0.0.1:9", true),
            "already_running",
        );
        let signed_in = password_sign_in(&second, "alice".into(), "pw".into(), None).await;
        assert_code(signed_in, "already_running");
        // Nor may it end the session or forget the service of the first one.
        assert_code(sign_out(&second).await, "already_running");
        let configured = super::super::window::configure(&second, "http://127.0.0.1:10").await;
        assert_code(configured, "already_running");

        assert_eq!(files_of(&first), before);
        assert_eq!(stored_key(&first, ""), None);
        // The first one still may.
        assert_code(restore(&first).await, "cache_unreadable");
    }

    #[tokio::test]
    async fn reset_sets_the_cache_aside_and_a_new_sign_in_works() {
        // A key that does not open the cache; no key at all (it was lost); and no key
        // with only what is left of the cache in `-wal` and `-shm`.
        for case in ["wrong key", "no key", "only wal"] {
            let server = SessionServer::start();
            let state = server.state();
            write_cache(&state, [7; 32]);
            if case == "wrong key" {
                store_key(&state, &hex(&[8; 32]));
            }
            if case == "only wal" {
                let path = state.cache_path();
                std::fs::remove_file(path).unwrap();
                for (ending, bytes) in [("-wal", b"synthetic wal"), ("-shm", b"synthetic shm")] {
                    let mut file = path.as_os_str().to_owned();
                    file.push(ending);
                    std::fs::write(file, bytes).unwrap();
                }
            }
            let before = files_of(&state);
            assert_code(restore(&state).await, "cache_unreadable");

            let aside = reset_cache(&state).await.unwrap();
            assert!(!aside.key_not_kept, "{case}");
            assert!(
                aside.suffix.starts_with(".unreadable-"),
                "{case}: {}",
                aside.suffix
            );
            // Nothing was deleted: every file is there under the suffix, unchanged.
            let renamed = before
                .into_iter()
                .map(|(name, bytes)| (format!("{name}{}", aside.suffix), bytes))
                .collect::<std::collections::BTreeMap<_, _>>();
            assert!(!renamed.is_empty());
            assert_eq!(files_of(&state), renamed, "{case}");
            // The old key, if there was one, is kept under the same suffix.
            let kept = (case == "wrong key").then(|| hex(&[8; 32]));
            assert_eq!(stored_key(&state, &aside.suffix), kept, "{case}");
            assert_eq!(stored_key(&state, ""), None, "{case}");

            check_cache(&state, &server.base, true).unwrap();
            server.sign_in(&state, "alice", "T0").await;
            assert!(state.cache_path().exists());
            assert!(stored_key(&state, "").is_some());
            end_the_process(&state).await;
            assert!(at_once(restore(&state)).await.unwrap(), "{case}");
        }
    }

    /// Once the files are renamed the reset has happened, also when the keychain then
    /// refuses to store the key under the new name.
    #[tokio::test]
    async fn reset_whose_key_was_not_kept_reports_the_files_set_aside() {
        let state = DesktopState::for_tests("http://127.0.0.1:9");
        write_cache(&state, [7; 32]);
        store_key(&state, &hex(&[8; 32]));
        // The suffix is the time of the reset: every name it can have in the next seconds.
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis();
        for millis in now..now + 3000 {
            let account = format!("{}.unreadable-{millis}", state.cache_key_account());
            let entry = cache_key_entry(&account).unwrap();
            let cred: &mock::Cred = entry.as_any().downcast_ref().unwrap();
            cred.set_error(KeyringError::NoStorageAccess(Box::new(
                std::io::Error::other("synthetic refused write"),
            )));
        }

        let aside = reset_cache(&state).await.expect("the files were set aside");
        assert!(aside.key_not_kept);
        assert!(!state.cache_path().exists());
        let mut moved = state.cache_path().as_os_str().to_owned();
        moved.push(&aside.suffix);
        assert!(std::path::Path::new(&moved).exists());
        // The key stays the current one, and still opens the old data.
        assert_eq!(stored_key(&state, ""), Some(hex(&[8; 32])));
        assert_eq!(stored_key(&state, &aside.suffix), None);
    }

    /// A folder that cannot be looked into is not an empty one.
    #[cfg(unix)]
    #[tokio::test]
    async fn unreadable_folder_is_no_reason_for_a_new_key() {
        use std::os::unix::fs::PermissionsExt;
        let state = DesktopState::for_tests("http://127.0.0.1:9");
        write_cache(&state, [7; 32]);
        let folder = state.cache_path().parent().unwrap().to_path_buf();
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read_dir(&folder).is_ok() {
            // Root reads every folder: nothing to test here.
            std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).unwrap();
            eprintln!("skipped: the folder stays readable without permissions (root)");
            return;
        }
        let checked = check_cache(&state, "http://127.0.0.1:9", true);
        let restored = restore(&state).await;
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).unwrap();

        assert_code(checked, "cache_unavailable");
        assert_code(restored, "cache_unavailable");
        assert_eq!(stored_key(&state, ""), None);
        assert!(state.cache_path().exists());
    }

    /// Only another Kamori is "already open". A folder that cannot hold the lock makes
    /// the cache unusable, and says so.
    #[tokio::test]
    async fn instance_lock_failure_is_reported_as_an_unusable_folder() {
        let blocker = std::env::temp_dir().join(format!("kamori-not-a-folder-{}", Uuid::new_v4()));
        std::fs::write(&blocker, b"a file where the folder should be").unwrap();
        let path = blocker.join(".kamori/local-cache.sqlite3");
        let state =
            DesktopState::new("http://127.0.0.1:9", &path, "local-cache-key-test-blocked").unwrap();

        assert_code(restore(&state).await, "cache_unavailable");
        assert_code(reset_cache(&state).await, "cache_unavailable");
        assert_eq!(stored_key(&state, ""), None);
        std::fs::remove_file(blocker).unwrap();
    }

    #[tokio::test]
    async fn cache_error_at_sign_in_leaves_no_server_session() {
        let (base, seen) = route_server(|_, _| ("500 Internal Server Error", Vec::new()));
        let state = DesktopState::for_tests(&base);
        write_cache(&state, [7; 32]);

        let signed_in = password_sign_in(&state, "alice".into(), "pw".into(), None).await;
        assert_code(signed_in, "cache_unreadable");
        // The second step after TOTP asks the server as well.
        *state.pending_totp_login.lock().await = Some(PendingTotpLogin {
            username: "alice".into(),
            continuation_token: "synthetic".into(),
            export_key: vec![1; 64],
        });
        let continued =
            password_sign_in(&state, "alice".into(), "pw".into(), Some("123456".into())).await;
        assert_code(continued, "cache_unreadable");
        let started = start_browser_login(&state, |_| panic!("no browser")).await;
        assert_code(started, "cache_unreadable");
        *state.pending_browser_login.lock().await = Some(PendingBrowserLogin {
            flow_id: Uuid::new_v4(),
            hpke_private_key: Zeroizing::new([42; 32]),
        });
        let flow = state
            .pending_browser_login
            .lock()
            .await
            .as_ref()
            .unwrap()
            .flow_id;
        let polled = poll_browser_login(&state, flow.to_string(), "secret".into()).await;
        assert_code(polled, "cache_unreadable");

        assert!(
            seen.lock().unwrap().is_empty(),
            "{:?}",
            seen.lock().unwrap()
        );
        assert_eq!(stored_key(&state, ""), None);
    }

    #[tokio::test]
    async fn totp_required_has_its_own_code() {
        let (base, _) = route_server(|_, _| ("500 Internal Server Error", Vec::new()));
        let state = DesktopState::for_tests(&base);
        let response = OpaqueSigninFinishResponse {
            access_token: None,
            refresh_token: None,
            refresh_token_id: None,
            totp_verified: false,
            encrypted_master_key: Vec::new(),
            public_key_bundle: Vec::new(),
            totp_continuation_token: Some("continue".into()),
            device_enrollment_token: None,
        };
        let session = IssuedSession::new(state.http().clone(), &base, None);
        let login = DesktopOpaqueLogin {
            issued: Issued {
                answer: response,
                session,
            },
            export_key: vec![1; 64],
        };
        let mut attempt = state.session_changes.begin_sign_in();
        assert_code(
            finish_password_login(&state, &mut attempt, "alice".into(), &base, login).await,
            "totp_required",
        );
        assert!(state.pending_totp_login.lock().await.is_some());
    }

    // --- Timeouts, and codes that survive a server session already issued. ---

    /// Accepts connections and never answers. The sockets stay open: a dropped one would
    /// end a request without any timeout.
    fn silent_server() -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            let mut held = Vec::new();
            for stream in listener.incoming() {
                held.push(stream.unwrap());
            }
        });
        base
    }

    /// The tests wait for a second; the real client waits for twenty.
    fn short_client() -> reqwest::Client {
        // Only a test builds a client of its own, to shorten the timeouts.
        #[allow(clippy::disallowed_methods)]
        reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(1))
            .timeout(std::time::Duration::from_secs(1))
            .build()
            .unwrap()
    }

    /// Fails the test, instead of hanging it, when a request has no timeout.
    async fn within_five_seconds<T>(what: &str, future: impl Future<Output = T>) -> T {
        tokio::time::timeout(std::time::Duration::from_secs(5), future)
            .await
            .unwrap_or_else(|_| panic!("{what}: no timeout"))
    }

    #[tokio::test]
    async fn every_request_has_a_timeout() {
        let base = silent_server();
        let state = DesktopState::for_tests_with_http(&base, short_client());

        let signed_in = password_sign_in(&state, "alice".into(), "pw".into(), None);
        assert_code(
            within_five_seconds("password sign-in", signed_in).await,
            "unavailable",
        );

        let started = start_browser_login(&state, |_| panic!("no browser"));
        assert_code(
            within_five_seconds("browser sign-in start", started).await,
            "unavailable",
        );

        let flow_id = Uuid::new_v4();
        *state.pending_browser_login.lock().await = Some(PendingBrowserLogin {
            flow_id,
            hpke_private_key: Zeroizing::new([42; 32]),
        });
        let polled = poll_browser_login(&state, flow_id.to_string(), "secret".into());
        assert_code(
            within_five_seconds("browser sign-in poll", polled).await,
            "unavailable",
        );

        // Creating a space needs the session's runner, whose requests have the timeouts
        // of `cloud_http_client()` in core. Without one nothing is sent.
        let signed_out_state = DesktopState::for_tests_with_http(&base, short_client());
        store_account_master_key_secure(&base, "alice", &[21; 32]).unwrap();
        signed_out_state.set_username(Some("alice".into())).await;
        let created = super::super::collections::create_space(&signed_out_state, "Family".into());
        assert_code(
            within_five_seconds("create space", created).await,
            "session_ended",
        );

        // Signing out waits for this request before it erases anything.
        let revoked = revoke_refresh_session(state.http(), &base, "T0");
        assert_code(within_five_seconds("revoke", revoked).await, "unavailable");
    }

    #[tokio::test]
    async fn keychain_failure_while_adopting_a_session_keeps_its_code() {
        let server = SessionServer::start();
        let state = server.state();
        fail_next_keychain_call(&state);
        let session = NewSession {
            base: &server.base,
            username: "alice",
            access_token: "A0",
            refresh_token: "T0",
            enrollment_token: "E0",
            master_key: &[21; 32],
        };

        let error = sign_in_with(&state, session).await.unwrap_err();

        assert_eq!(error.code, "keychain_unavailable", "{error}");
        // No session is kept, here or at the server.
        assert!(state.require_access_token().await.is_err());
        assert_eq!(state.refresh_token().await, None);
        assert_eq!(*server.revoked.lock().unwrap(), ["T0"]);
    }

    #[tokio::test]
    async fn refused_browser_sign_in_is_not_an_ended_session() {
        let (base, _) = route_server(|_, _| {
            let body = rmp_serde::to_vec_named(&serde_json::json!({
                "code": "unauthenticated", "message": "expired", "request_id": "r1",
            }))
            .unwrap();
            ("401 Unauthorized", body)
        });
        let state = DesktopState::for_tests(&base);

        let started = start_browser_login(&state, |_| panic!("no browser")).await;
        assert_code(started, "unauthenticated");

        let flow_id = Uuid::new_v4();
        *state.pending_browser_login.lock().await = Some(PendingBrowserLogin {
            flow_id,
            hpke_private_key: Zeroizing::new([42; 32]),
        });
        let polled = poll_browser_login(&state, flow_id.to_string(), "secret".into()).await;
        assert_code(polled, "unauthenticated");
    }

    // --- One runner for the whole session. ---

    use super::super::{
        bridge::{connection_info, rotate_dav, run_sync, start_listener, stop_listener},
        collections::create_space,
        common::{load_or_create_device_secrets, stored_cache_key},
    };
    use crypto_core_lib::{
        local_bridge_runner::{RefreshCredentialStore, SpaceRecord},
        pim::{PimResourceKind, PimValue},
    };

    async fn the_runner(state: &DesktopState) -> LocalBridgeRunner {
        let runner = state.bridge.lock().await.clone();
        runner.expect("signed in, the session has its runner")
    }

    async fn queue_an_edit(runner: &LocalBridgeRunner, space_id: Uuid) {
        let fields = std::collections::BTreeMap::from([(
            "title".to_string(),
            PimValue::Text("Milk".into()),
        )]);
        runner
            .upsert_pim_item(space_id, Uuid::new_v4(), PimResourceKind::Task, fields)
            .await
            .unwrap();
    }

    /// The cache opened as alice's: her remembered spaces, and how many of her edits
    /// wait to be sent.
    async fn kept_for_alice(state: &DesktopState, base: &str) -> (Vec<SpaceRecord>, u32) {
        let key = stored_cache_key(state).unwrap().unwrap();
        // The sign-out erased the scope of her session; this one only reads.
        RefreshCredentialStore::start_session(state.cache_path(), key, base, "alice", "A9", "T9")
            .unwrap();
        let identity = load_or_create_device_secrets(base, "alice")
            .unwrap()
            .bridge_identity();
        let config = LocalBridgeConfig::new(state.cache_path(), base, "A9")
            .with_sqlite_key(key)
            .with_device_identity(identity);
        let runner = LocalBridgeRunner::new(config).unwrap();
        let spaces = runner.remembered_spaces().await.unwrap();
        let statuses = runner.space_statuses().await.unwrap();
        (spaces, statuses.iter().map(|status| status.pending).sum())
    }

    #[tokio::test]
    async fn sync_runs_without_the_dav_server() {
        let server = SessionServer::start();
        let state = server.state();
        server.sign_in(&state, "alice", "T0").await;
        let space = create_space(&state, "Family".into()).await.unwrap();
        let runner = the_runner(&state).await;
        assert!(!runner.is_running().await);

        queue_an_edit(&runner, Uuid::parse_str(&space.id).unwrap()).await;
        at_once(run_sync(&state)).await.unwrap();

        assert_eq!(server.count_exactly("POST /operations"), 1);
        assert!(!runner.is_running().await, "the listener was never needed");
        assert!(!state.snapshot().await.server.running);
    }

    #[tokio::test]
    async fn restore_starts_the_listener_that_was_on() {
        let server = SessionServer::start();
        let state = server.state();
        server.sign_in(&state, "alice", "T0").await;
        start_listener(&state).await.unwrap();

        let state = server.restart(state).await;
        assert!(at_once(restore(&state)).await.unwrap());

        assert!(
            state.snapshot().await.server.running,
            "the listener that was on runs again"
        );
        let address = the_runner(&state).await.local_addr().await.unwrap();
        std::net::TcpStream::connect(address).expect("DAV apps reach it");
    }

    #[tokio::test]
    async fn stopped_listener_stays_stopped_after_restore() {
        let server = SessionServer::start();
        let state = server.state();
        server.sign_in(&state, "alice", "T0").await;
        start_listener(&state).await.unwrap();
        stop_listener(&state).await.unwrap();
        // Only the listener stops: the session and its sync go on.
        assert!(!the_runner(&state).await.is_running().await);

        let state = server.restart(state).await;
        assert!(at_once(restore(&state)).await.unwrap());

        assert!(!the_runner(&state).await.is_running().await);
        assert!(!state.snapshot().await.server.running);
    }

    #[tokio::test]
    async fn rotated_dav_password_reaches_the_running_listener() {
        let server = SessionServer::start();
        let state = server.state();
        server.sign_in(&state, "alice", "T0").await;
        start_listener(&state).await.unwrap();
        let before = connection_info(&state).await.unwrap();

        let after = rotate_dav(&state).await.unwrap();

        assert_ne!(before.password, after.password);
        let runner = the_runner(&state).await;
        assert!(runner.is_running().await);
        let address = runner.local_addr().await.unwrap();
        let http = cloud_http_client().unwrap();
        let status = |username: String, password: String| {
            let http = http.clone();
            async move {
                http.request(
                    reqwest::Method::from_bytes(b"PROPFIND").unwrap(),
                    format!("http://{address}/"),
                )
                .basic_auth(username, Some(password))
                .header("Depth", "0")
                .send()
                .await
                .unwrap()
                .status()
            }
        };
        assert_eq!(
            status(before.username, before.password).await,
            reqwest::StatusCode::UNAUTHORIZED
        );
        assert_ne!(
            status(after.username, after.password).await,
            reqwest::StatusCode::UNAUTHORIZED
        );
    }

    /// A space whose role the server does not name as one that writes is read-only.
    #[tokio::test]
    async fn space_roles_from_the_server_are_remembered() {
        let server = SessionServer::start();
        let secrets = load_or_create_device_secrets(&server.base, "alice").unwrap();
        let roles = [
            ("owner", false),
            ("editor", false),
            ("reader", true),
            ("auditor", true),
            ("", true),
        ];
        let mut expected = std::collections::BTreeMap::new();
        for (number, (role, read_only)) in roles.into_iter().enumerate() {
            let key = [40 + number as u8; 32];
            let space_id = Uuid::new_v4();
            let package = DeviceKeyPackage {
                device_id: secrets.device_id,
                key_epoch: 1,
                encrypted_key_package: rmp_serde::to_vec_named(
                    &CryptoEngine::encrypt_group_key_for_peer(&key, &secrets.hpke_public_key)
                        .unwrap(),
                )
                .unwrap(),
            };
            server.spaces.lock().unwrap().push(SpaceSummary {
                space_id,
                role: role.into(),
                key_epoch: 1,
                history_start_seq: 0,
                current_state_start_seq: 0,
                encrypted_metadata: secret_vault::encrypt(
                    &key,
                    &rmp_serde::to_vec_named(&serde_json::json!({"name": role})).unwrap(),
                )
                .unwrap(),
                device_key_packages: vec![package],
            });
            expected.insert(space_id, read_only);
        }
        let state = server.state();

        server.sign_in(&state, "alice", "T0").await;

        let remembered = the_runner(&state).await.remembered_spaces().await.unwrap();
        let remembered = remembered
            .iter()
            .map(|space| (space.space_id, space.read_only))
            .collect::<std::collections::BTreeMap<_, _>>();
        assert_eq!(remembered, expected);
    }

    #[tokio::test]
    async fn sign_out_forgets_spaces_and_keeps_the_queue() {
        // Without a runner: the app has started again, and nothing has restored the
        // session (or a restore gave up). The session is only in the keychain and the cache.
        let server = SessionServer::start();
        let state = server.state();
        server.sign_in(&state, "alice", "T0").await;
        let state = server.restart(state).await;
        let key = stored_cache_key(&state).unwrap().unwrap();
        let identity = load_or_create_device_secrets(&server.base, "alice")
            .unwrap()
            .bridge_identity();
        let config = LocalBridgeConfig::new(state.cache_path(), &server.base, "A0")
            .with_sqlite_key(key)
            .with_device_identity(identity);
        let earlier = LocalBridgeRunner::new(config).unwrap();
        let space_id = Uuid::new_v4();
        let space = SpaceRecord {
            space_id,
            name: "Family".into(),
            key_epoch: 1,
            cmk: [5; 32],
            sync_start_seq: 0,
            read_only: false,
        };
        earlier.remember_space(space).await.unwrap();
        queue_an_edit(&earlier, space_id).await;
        drop(earlier);
        assert!(state.bridge.lock().await.is_none());

        let signed_out = sign_out(&state).await.unwrap();

        assert_eq!(signed_out.warning, None);
        let (spaces, pending) = kept_for_alice(&state, &server.base).await;
        assert!(spaces.is_empty(), "without a runner: {spaces:?}");
        assert_eq!(pending, 1, "without a runner");

        // With the runner of the session.
        let server = SessionServer::start();
        server
            .operations_down
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let state = server.state();
        server.sign_in(&state, "alice", "T0").await;
        let created = create_space(&state, "Family".into()).await.unwrap();
        let runner = the_runner(&state).await;
        assert_eq!(runner.remembered_spaces().await.unwrap().len(), 1);
        queue_an_edit(&runner, Uuid::parse_str(&created.id).unwrap()).await;
        drop(runner);

        let signed_out = sign_out(&state).await.unwrap();

        assert_eq!(signed_out.warning, None);
        let (spaces, pending) = kept_for_alice(&state, &server.base).await;
        assert!(spaces.is_empty(), "with a runner: {spaces:?}");
        assert_eq!(pending, 1, "with a runner");
    }

    /// A space someone shared with alice in `role`, with a key package for this device.
    fn shared_space(
        secrets: &DesktopDeviceSecrets,
        role: &str,
        key: [u8; 32],
    ) -> (Uuid, SpaceSummary) {
        let space_id = Uuid::new_v4();
        let package = DeviceKeyPackage {
            device_id: secrets.device_id,
            key_epoch: 1,
            encrypted_key_package: rmp_serde::to_vec_named(
                &CryptoEngine::encrypt_group_key_for_peer(&key, &secrets.hpke_public_key).unwrap(),
            )
            .unwrap(),
        };
        let summary = SpaceSummary {
            space_id,
            role: role.into(),
            key_epoch: 1,
            history_start_seq: 0,
            current_state_start_seq: 0,
            encrypted_metadata: secret_vault::encrypt(
                &key,
                &rmp_serde::to_vec_named(&serde_json::json!({"name": role})).unwrap(),
            )
            .unwrap(),
            device_key_packages: vec![package],
        };
        (space_id, summary)
    }

    /// Once a sign-out has begun, no DAV app reaches the listener: the remembered roles
    /// are forgotten afterwards, and a space without one would count as writable.
    #[tokio::test]
    async fn sign_out_stops_the_listener_before_it_forgets_the_spaces() {
        let server = SessionServer::start();
        let secrets = load_or_create_device_secrets(&server.base, "alice").unwrap();
        let (space_id, summary) = shared_space(&secrets, "reader", [44; 32]);
        server.spaces.lock().unwrap().push(summary);
        let state = server.state();
        server.sign_in(&state, "alice", "T0").await;
        start_listener(&state).await.unwrap();
        let dav = connection_info(&state).await.unwrap();
        let address = the_runner(&state).await.local_addr().await.unwrap();
        let (mut arrivals, release) = server.hold("/auth/logout");

        let signed_out = signing_out(&state);
        at_once(arrivals.recv()).await.unwrap();
        let put = cloud_http_client()
            .unwrap()
            .put(format!("http://{address}/caldav/{space_id}/milk.ics"))
            .basic_auth(dav.username, Some(dav.password))
            .header(reqwest::header::CONTENT_TYPE, "text/calendar")
            .body("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VTODO\r\nUID:milk\r\nSUMMARY:Milk\r\nEND:VTODO\r\nEND:VCALENDAR\r\n")
            .send()
            .await;
        server.release(release);
        at_once(signed_out).await.unwrap().unwrap();

        assert!(
            put.is_err(),
            "the listener still answered during the sign-out: {:?}",
            put.map(|response| response.status())
        );
        let (spaces, pending) = kept_for_alice(&state, &server.base).await;
        assert!(spaces.is_empty(), "{spaces:?}");
        assert_eq!(pending, 0);
    }

    /// Two updates of the spaces at once: the one that asked first ends last. Every
    /// space the runner knows is still remembered, with the server's current role.
    #[tokio::test]
    async fn an_older_update_of_the_spaces_does_not_forget_a_newer_space() {
        let server = SessionServer::start();
        let secrets = load_or_create_device_secrets(&server.base, "alice").unwrap();
        let state = server.state();
        server.sign_in(&state, "alice", "T0").await;
        // The first update has its list, without the space, and waits for the rest.
        let (mut arrivals, release) = server.hold("/spaces/recovery-key-packages");
        let older = {
            let state = state.clone();
            tokio::spawn(async move { run_sync(&state).await })
        };
        at_once(arrivals.recv()).await.unwrap();
        // Now the space is shared, and a second update finds it.
        let (space_id, summary) = shared_space(&secrets, "reader", [45; 32]);
        server.spaces.lock().unwrap().push(summary);
        *server.held.lock().unwrap() = None;
        let mut newer = {
            let state = state.clone();
            tokio::spawn(async move { run_sync(&state).await })
        };
        // It may finish now, or wait for the older one.
        let early = tokio::time::timeout(std::time::Duration::from_millis(300), &mut newer).await;
        drop(release);
        at_once(older).await.unwrap().unwrap();
        match early {
            Ok(finished) => finished.unwrap().unwrap(),
            Err(_) => at_once(newer).await.unwrap().unwrap(),
        };

        let runner = the_runner(&state).await;
        let remembered = runner
            .remembered_spaces()
            .await
            .unwrap()
            .iter()
            .map(|space| (space.space_id, space.read_only))
            .collect::<std::collections::BTreeMap<_, _>>();
        assert_eq!(
            remembered,
            std::collections::BTreeMap::from([(space_id, true)])
        );
        for status in runner.space_statuses().await.unwrap() {
            assert!(
                !status.available || remembered.contains_key(&status.space_id),
                "{} has a key but no remembered role",
                status.space_id
            );
        }
        assert!(
            state
                .collections
                .read()
                .await
                .contains_key(&space_id.to_string())
        );
    }
}
