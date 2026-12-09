use ed25519_dalek::SigningKey;
use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    CryptoEngine, EncryptedGroupKey,
    local_bridge_runner::{CloudError, LocalDeviceIdentity},
    secret_vault,
};

use super::{
    state::{
        MOBILE_ACCOUNT_MASTER_KEY, MOBILE_COLLECTION_KEYS, MOBILE_DEVICE_SECRETS,
        MOBILE_REFRESH_TOKEN, MOBILE_RUNNER, MOBILE_SYNC_STARTS,
    },
    transport::{
        delete_msgpack_with_auth_refresh, encode_msgpack, get_msgpack_with_auth_refresh, ui_error,
        post_msgpack_with_auth_refresh,
    },
    types::{
        MobileCollection, MobileCreateSpaceRequest, MobileCreateSpaceResponse,
        MobileDeviceKeyPackage, MobileDeviceSecrets, MobileListRecoveryKeyPackagesResponse,
        MobileListSpacesResponse, MobileProvisionResult, MobileSpaceSummary, MobilePutDeviceKeyPackageRequest,
        MobilePutRecoveryKeyPackageRequest, MobileRegisterDeviceRequest,
        MobileRegisterDeviceResponse, MobileSpaceLifecycleResponse, MobileStoredResponse,
    },
};

#[derive(Deserialize, Serialize)]
struct SpaceMetadata {
    #[serde(rename = "version")]
    #[serde(default = "metadata_version")]
    _version: u8,
    #[serde(rename = "kind")]
    #[serde(default = "metadata_kind")]
    _kind: String,
    name: Option<String>,
}

const fn metadata_version() -> u8 {
    1
}

fn metadata_kind() -> String {
    "pim".to_string()
}

pub(super) fn generate_device_secrets() -> MobileDeviceSecrets {
    let hpke = CryptoEngine::generate_x25519_keypair();
    let mut signing_private_key = [0_u8; 32];
    OsRng.fill_bytes(&mut signing_private_key);
    MobileDeviceSecrets {
        device_id: Uuid::new_v4().to_string(),
        signing_private_key,
        hpke_private_key: hpke.private_key,
        hpke_public_key: hpke.public_key,
    }
}

pub(super) fn wrap_recovery_space_key(
    account_master_key: &[u8; 32],
    space_key: &[u8; 32],
) -> Result<Vec<u8>, String> {
    let identity = CryptoEngine::derive_account_recovery_keypair(account_master_key);
    let encrypted = CryptoEngine::encrypt_group_key_for_peer(space_key, &identity.public_key)
        .map_err(|error| error.to_string())?;
    rmp_serde::to_vec_named(&encrypted).map_err(|error| error.to_string())
}

fn unwrap_recovery_space_key(
    account_master_key: &[u8; 32],
    package: &[u8],
) -> Result<[u8; 32], String> {
    let encrypted: EncryptedGroupKey =
        rmp_serde::from_slice(package).map_err(|error| error.to_string())?;
    let identity = CryptoEngine::derive_account_recovery_keypair(account_master_key);
    CryptoEngine::decrypt_group_key_from_peer(&encrypted, &identity.private_key)
        .map_err(|error| error.to_string())
}

/// The current key of a space and whether this device's own package gave it.
/// A missing, undecodable or undecryptable package is `None`, never an error: one
/// space must not stop the update of the others.
fn usable_space_key(
    space: &MobileSpaceSummary,
    device_id: Uuid,
    device: &MobileDeviceSecrets,
    recovery_packages: &std::collections::HashMap<(Uuid, u32), Vec<u8>>,
    account_master_key: &[u8; 32],
) -> Option<([u8; 32], bool)> {
    let from_device = space
        .device_key_packages
        .iter()
        .find(|package| package.device_id == device_id && package.key_epoch == space.key_epoch)
        .and_then(|package| {
            let encrypted: EncryptedGroupKey =
                rmp_serde::from_slice(&package.encrypted_key_package).ok()?;
            CryptoEngine::decrypt_group_key_from_peer(&encrypted, &device.hpke_private_key).ok()
        });
    if let Some(key) = from_device {
        return Some((key, true));
    }
    let package = recovery_packages.get(&(space.space_id, space.key_epoch))?;
    unwrap_recovery_space_key(account_master_key, package)
        .ok()
        .map(|key| (key, false))
}

/// A refusal to store one key package leaves the key usable and is retried at the
/// next update; any other failure is temporary and ends the update.
fn tolerate_refusal<T>(
    result: anyhow::Result<(T, Option<(String, String)>)>,
    space_id: Uuid,
    what: &str,
) -> Result<Option<(String, String)>, String> {
    match result {
        Ok((_, rotated)) => Ok(rotated),
        Err(error)
            if matches!(
                error.downcast_ref::<CloudError>(),
                Some(CloudError::Refused { .. })
            ) =>
        {
            tracing::warn!(%space_id, what, "the server refused to store a key package; trying again at the next update");
            Ok(None)
        }
        Err(error) => Err(ui_error(error)),
    }
}

pub(super) async fn mobile_provision_device_and_spaces_impl(
    cloud_base_url: String,
    access_token: String,
    account_master_key: [u8; 32],
    platform: String,
    device_enrollment_token: Option<String>,
    existing_device: Option<MobileDeviceSecrets>,
) -> Result<MobileProvisionResult, String> {
    let cloud_base_url = crate::local_bridge_runner::normalize_cloud_base_url(&cloud_base_url)
        .map_err(|error| error.to_string())?;
    let platform = platform.trim().to_ascii_lowercase();
    if !matches!(platform.as_str(), "android" | "ios") {
        return Err("mobile platform must be android or ios".to_string());
    }
    let device = existing_device.unwrap_or_else(generate_device_secrets);
    let device_id = Uuid::parse_str(&device.device_id)
        .map_err(|error| format!("invalid mobile device id: {error}"))?;
    let signing_public_key = SigningKey::from_bytes(&device.signing_private_key)
        .verifying_key()
        .to_bytes();
    let encrypted_name = secret_vault::encrypt(
        &account_master_key,
        if platform == "ios" {
            b"iPhone or iPad"
        } else {
            b"Android device"
        },
    )
    .map_err(|error| error.to_string())?;
    // Restore/configure has already anchored the runtime to the account vault.
    // A caller's persisted access token can lag the durable native generation.
    let configured = super::state::MOBILE_BRIDGE_RUNTIME
        .lock()
        .await
        .last_config
        .clone();
    let mut current_access_token = if let Some(config) = configured {
        if config.cloud_base_url != cloud_base_url {
            return Err("configured mobile endpoint does not match provisioning endpoint".into());
        }
        super::bridge::mobile_runner()
            .await?
            .current_access_token()
            .await
    } else {
        access_token
    };
    let refresh_token = MOBILE_REFRESH_TOKEN.lock().await.clone();
    if let Some(enrollment_token) = device_enrollment_token {
        let register_body = encode_msgpack(&MobileRegisterDeviceRequest {
            enrollment_token,
            device_id,
            signing_public_key: signing_public_key.to_vec(),
            hpke_public_key: device.hpke_public_key.to_vec(),
            encrypted_name,
            platform,
        })?;
        let (_registered, rotated): (MobileRegisterDeviceResponse, Option<(String, String)>) =
            post_msgpack_with_auth_refresh(
                &cloud_base_url,
                "/devices",
                register_body,
                &current_access_token,
                refresh_token.as_deref(),
            )
            .await.map_err(ui_error)?;
        if let Some((new_access_token, _)) = rotated {
            current_access_token = new_access_token;
        }
    }

    let refresh_token = MOBILE_REFRESH_TOKEN.lock().await.clone();
    let (spaces, rotated): (MobileListSpacesResponse, Option<(String, String)>) =
        get_msgpack_with_auth_refresh(
            &cloud_base_url,
            "/spaces",
            &current_access_token,
            refresh_token.as_deref(),
        )
        .await.map_err(ui_error)?;
    if let Some((new_access_token, _)) = rotated {
        current_access_token = new_access_token;
    }

    let refresh_token = MOBILE_REFRESH_TOKEN.lock().await.clone();
    let (recovery, rotated): (MobileListRecoveryKeyPackagesResponse, Option<(String, String)>) =
        get_msgpack_with_auth_refresh(
            &cloud_base_url,
            "/spaces/recovery-key-packages",
            &current_access_token,
            refresh_token.as_deref(),
        )
        .await.map_err(ui_error)?;
    if let Some((new_access_token, _)) = rotated {
        current_access_token = new_access_token;
    }
    let recovery_packages = recovery
        .packages
        .into_iter()
        .map(|package| {
            (
                (package.space_id, package.key_epoch),
                package.encrypted_key_package,
            )
        })
        .collect::<std::collections::HashMap<_, _>>();

    let listed_spaces = spaces
        .spaces
        .iter()
        .map(|space| space.space_id)
        .collect::<std::collections::BTreeSet<_>>();
    let previous_keys = MOBILE_COLLECTION_KEYS.lock().await.clone();
    let previous_starts = MOBILE_SYNC_STARTS.lock().await.clone();
    let mut collections = Vec::new();
    let mut runtime_keys = std::collections::HashMap::new();
    let mut sync_starts = std::collections::HashMap::new();
    for space in spaces.spaces {
        let space_name = |key: &[u8; 32]| {
            secret_vault::decrypt(key, &space.encrypted_metadata)
                .ok()
                .and_then(|bytes| rmp_serde::from_slice::<SpaceMetadata>(&bytes).ok())
                .and_then(|metadata| metadata.name)
                .filter(|name| !name.trim().is_empty())
                .unwrap_or_else(|| format!("Space {}", &space.space_id.to_string()[..8]))
        };
        let Some((key, from_device_package)) = usable_space_key(
            &space,
            device_id,
            &device,
            &recovery_packages,
            &account_master_key,
        ) else {
            let id = space.space_id.to_string();
            let Some((key_epoch, key)) = previous_keys.get(&id).copied() else {
                tracing::warn!(space_id = %id, key_epoch = space.key_epoch, "skipped a space without a usable key package");
                continue;
            };
            tracing::warn!(space_id = %id, key_epoch = space.key_epoch, "kept the previous key of a space without a usable key package");
            let sync_start = previous_starts.get(&id).copied().unwrap_or(0);
            // Both start fields carry the old start: the app registers the larger one, and
            // the new epoch's start would skip history the old key can still read. The new
            // metadata is sealed with the new key, so an empty name means "keep yours".
            let name = secret_vault::decrypt(&key, &space.encrypted_metadata)
                .ok()
                .and_then(|bytes| rmp_serde::from_slice::<SpaceMetadata>(&bytes).ok())
                .and_then(|metadata| metadata.name)
                .unwrap_or_default();
            collections.push(MobileCollection {
                collection_id: id.clone(),
                name,
                role: space.role,
                key_epoch,
                history_start_seq: sync_start,
                current_state_start_seq: sync_start,
                collection_key: key,
                // The metadata is sealed with a key this device does not have.
                unsnapshotted: false,
                unsnapshotted_too_large: false,
            });
            runtime_keys.insert(id.clone(), (key_epoch, key));
            sync_starts.insert(id, sync_start);
            continue;
        };
        if !from_device_package {
            let encrypted =
                CryptoEngine::encrypt_group_key_for_peer(&key, &device.hpke_public_key)
                    .map_err(|error| error.to_string())?;
            let body = encode_msgpack(&MobilePutDeviceKeyPackageRequest {
                package: MobileDeviceKeyPackage {
                    device_id,
                    key_epoch: space.key_epoch,
                    encrypted_key_package: rmp_serde::to_vec_named(&encrypted)
                        .map_err(|error| error.to_string())?,
                },
            })?;
            let refresh_token = MOBILE_REFRESH_TOKEN.lock().await.clone();
            let uploaded = post_msgpack_with_auth_refresh::<MobileStoredResponse>(
                &cloud_base_url,
                &format!("/spaces/{}/device-key-packages", space.space_id),
                body,
                &current_access_token,
                refresh_token.as_deref(),
            )
            .await;
            if let Some((new_access_token, _)) =
                tolerate_refusal(uploaded, space.space_id, "device")?
            {
                current_access_token = new_access_token;
            }
        }
        let recovery_body = encode_msgpack(&MobilePutRecoveryKeyPackageRequest {
            key_epoch: space.key_epoch,
            encrypted_key_package: wrap_recovery_space_key(&account_master_key, &key)?,
        })?;
        let refresh_token = MOBILE_REFRESH_TOKEN.lock().await.clone();
        let uploaded = post_msgpack_with_auth_refresh::<MobileStoredResponse>(
            &cloud_base_url,
            &format!("/spaces/{}/recovery-key-package", space.space_id),
            recovery_body,
            &current_access_token,
            refresh_token.as_deref(),
        )
        .await;
        if let Some((new_access_token, _)) = tolerate_refusal(uploaded, space.space_id, "recovery")?
        {
            current_access_token = new_access_token;
        }
        let name = space_name(&key);
        let marker = secret_vault::decrypt(&key, &space.encrypted_metadata)
            .ok()
            .and_then(|bytes| crate::space_metadata::unsnapshotted(&bytes));
        let unsnapshotted = marker.is_some();
        let unsnapshotted_too_large = marker.is_some_and(|marker| {
            marker.reason == crate::space_metadata::UnsnapshottedReason::TooLarge
        });
        runtime_keys.insert(space.space_id.to_string(), (space.key_epoch, key));
        sync_starts.insert(
            space.space_id.to_string(),
            space.history_start_seq.max(space.current_state_start_seq),
        );
        collections.push(MobileCollection {
            collection_id: space.space_id.to_string(),
            name,
            role: space.role,
            key_epoch: space.key_epoch,
            history_start_seq: space.history_start_seq,
            current_state_start_seq: space.current_state_start_seq,
            collection_key: key,
            unsnapshotted,
            unsnapshotted_too_large,
        });
    }
    // A runner built now would miss what is not in the statics yet.
    let live = MOBILE_RUNNER.lock().await;
    let previous_keys =
        std::mem::replace(&mut *MOBILE_COLLECTION_KEYS.lock().await, runtime_keys.clone());
    *MOBILE_SYNC_STARTS.lock().await = sync_starts.clone();
    *MOBILE_DEVICE_SECRETS.lock().await = Some(device.clone());
    *MOBILE_ACCOUNT_MASTER_KEY.lock().await = Some(account_master_key);
    if let Some(runner) = live.as_ref() {
        runner
            .set_device_identity(LocalDeviceIdentity {
                device_id,
                signing_private_key: device.signing_private_key,
            })
            .await;
        for space_id in previous_keys.keys().filter(|id| !runtime_keys.contains_key(*id)) {
            let _ = runner.unregister_collection_key(space_id).await;
        }
        for (space_id, (key_epoch, key)) in runtime_keys {
            let sync_start_seq = sync_starts.get(&space_id).copied().unwrap_or(0);
            runner
                .register_collection_key_epoch_from(space_id, key_epoch, key, sync_start_seq)
                .await
                .map_err(|error| error.to_string())?;
        }
        // After the keys of the lost spaces are gone: what they have not sent is held.
        // Not worth failing the update for: it holds again at the next one. Nothing of
        // the edits or of the error is logged.
        if runner
            .hold_edits_of_missing_spaces(&listed_spaces)
            .await
            .is_err()
        {
            tracing::warn!("could not hold the edits of the spaces that left the list");
        }
    }
    drop(live);

    Ok(MobileProvisionResult {
        access_token: current_access_token,
        device,
        collections,
    })
}

pub(super) async fn mobile_create_collection_impl(
    name: String,
) -> Result<MobileCollection, String> {
    let name = name.trim().to_string();
    if name.is_empty() || name.chars().count() > 120 {
        return Err("collection name must contain 1 to 120 characters".to_string());
    }
    let config = super::state::MOBILE_BRIDGE_RUNTIME
        .lock()
        .await
        .last_config
        .clone()
        .ok_or_else(|| "mobile sync has not been configured yet".to_string())?;
    let device = MOBILE_DEVICE_SECRETS
        .lock()
        .await
        .clone()
        .ok_or_else(|| "mobile device has not been provisioned".to_string())?;
    let device_id = Uuid::parse_str(&device.device_id)
        .map_err(|error| format!("invalid mobile device id: {error}"))?;
    let space_id = Uuid::new_v4();
    let key = CryptoEngine::random_symmetric_key().0;
    let metadata = rmp_serde::to_vec_named(&SpaceMetadata {
        _version: 1,
        _kind: "pim".to_string(),
        name: Some(name.clone()),
    })
    .map_err(|error| error.to_string())?;
    let encrypted_metadata =
        secret_vault::encrypt(&key, &metadata).map_err(|error| error.to_string())?;
    let encrypted_key = CryptoEngine::encrypt_group_key_for_peer(&key, &device.hpke_public_key)
        .map_err(|error| error.to_string())?;
    let account_master_key = MOBILE_ACCOUNT_MASTER_KEY
        .lock()
        .await
        .ok_or_else(|| "account master key is not loaded".to_string())?;
    let request = MobileCreateSpaceRequest {
        space_id,
        encrypted_metadata,
        device_key_packages: vec![MobileDeviceKeyPackage {
            device_id,
            key_epoch: 1,
            encrypted_key_package: rmp_serde::to_vec_named(&encrypted_key)
                .map_err(|error| error.to_string())?,
        }],
        encrypted_recovery_key_package: wrap_recovery_space_key(&account_master_key, &key)?,
    };
    let refresh_token = MOBILE_REFRESH_TOKEN.lock().await.clone();
    let (_created, _rotated): (MobileCreateSpaceResponse, Option<(String, String)>) =
        post_msgpack_with_auth_refresh(
            &config.cloud_base_url,
            "/spaces",
            encode_msgpack(&request)?,
            &config.access_token,
            refresh_token.as_deref(),
        )
        .await.map_err(ui_error)?;
    super::bridge::install_collection_key(space_id.to_string(), 1, 0, key).await?;
    Ok(MobileCollection {
        collection_id: space_id.to_string(),
        name,
        role: "owner".to_string(),
        key_epoch: 1,
        history_start_seq: 0,
        current_state_start_seq: 0,
        collection_key: key,
        unsnapshotted: false,
        unsnapshotted_too_large: false,
    })
}

pub(super) async fn mobile_move_collection_to_trash_impl(
    collection_id: String,
) -> Result<(), String> {
    let collection_id = Uuid::parse_str(&collection_id)
        .map_err(|error| format!("invalid collection id: {error}"))?;
    let config = super::state::MOBILE_BRIDGE_RUNTIME
        .lock()
        .await
        .last_config
        .clone()
        .ok_or_else(|| "mobile sync has not been configured yet".to_string())?;
    let refresh_token = MOBILE_REFRESH_TOKEN.lock().await.clone();
    let (response, _rotated): (MobileSpaceLifecycleResponse, Option<(String, String)>) =
        delete_msgpack_with_auth_refresh(
            &config.cloud_base_url,
            &format!("/spaces/{collection_id}"),
            &config.access_token,
            refresh_token.as_deref(),
        )
        .await.map_err(ui_error)?;
    if !response.changed {
        return Err("security space was not moved to trash".to_string());
    }
    super::bridge::forget_collection_key(&collection_id.to_string()).await;
    Ok(())
}
