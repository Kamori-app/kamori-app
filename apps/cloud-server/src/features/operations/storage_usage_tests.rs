// The operation-log quota as clients see it: usage with two limits, the
// owner account's state for members, and invite rotations over the soft
// limit. Included by `operations/lock_regressions.rs` for its fixtures.
use crate::features::{
    common::storage::{AccountStorageState, StorageUsage},
    spaces::dto::{CreateSpaceRequest, CreateSpaceResponse, ListSpacesResponse},
};
use super::rotation_bench::{error_code, rotation_request_body, send_rotation, snapshot_of, space_state};

use crate::features::operations::dto::{AppendOperationResponse, ListOperationsResponse};

/// What one fixture operation is charged: nonce, ciphertext, signature, 192.
const CHARGE: u64 = 24 + 2 + 64 + 192;
/// What the fixture's snapshot of `snapshot_of` is charged.
const SNAPSHOT_CHARGE: u64 = 24 + 32 + 64 + 192;

/// A router whose space and account log limits are the given hard limits.
async fn limited_http(pool: &PgPool, space_hard: u64, account_hard: u64) -> Http {
    let mut config = test_config();
    config.database_url = required_test_database_url();
    config.space_operation_storage_bytes = space_hard;
    config.account_operation_storage_bytes = account_hard;
    let store = Arc::new(InMemoryStore::new(Duration::from_secs(
        config.valkey_ttl_seconds,
    )));
    let mut state = AppState::new(pool.clone(), config, store).expect("app state");
    state.account_state_checks_enabled = false;
    let app = build_router(state.clone()).expect("router");
    Http { app, state }
}

/// Status and raw body of one request through the router.
async fn raw(
    api: &Http,
    user: Uuid,
    method: &str,
    uri: String,
    body: Vec<u8>,
) -> (StatusCode, Vec<u8>) {
    let token = api
        .state
        .issue_access_token(user, &format!("oplog-{user}"), Uuid::new_v4())
        .unwrap();
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/msgpack")
        .header(header::ACCEPT, "application/msgpack")
        .header(header::CONTENT_LENGTH, body.len())
        .body(Body::from(body))
        .unwrap();
    let response = api.app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    (status, bytes.to_vec())
}

fn encode<T: Serialize>(value: &T) -> Vec<u8> {
    let mut body = Vec::new();
    value
        .serialize(
            &mut rmp_serde::Serializer::new(&mut body)
                .with_struct_map()
                .with_human_readable(),
        )
        .unwrap();
    body
}

/// A response as the wire carries it: ids as text, as clients read them.
fn decode<T: serde::de::DeserializeOwned>(body: &[u8]) -> T {
    T::deserialize(&mut rmp_serde::Deserializer::new(body).with_human_readable())
        .unwrap_or_else(|error| panic!("{error}: code {:?}", error_code(body)))
}

async fn append_over_http(
    api: &Http,
    user: Uuid,
    envelope: &OperationEnvelopeV1,
) -> (StatusCode, Vec<u8>) {
    raw(
        api,
        user,
        "POST",
        "/operations".into(),
        encode(&AppendOperationRequest {
            envelope: envelope.clone(),
        }),
    )
    .await
}

async fn list_over_http(api: &Http, user: Uuid, space: Uuid) -> ListOperationsResponse {
    let (status, body) = raw(
        api,
        user,
        "GET",
        format!("/operations?space_id={space}"),
        Vec::new(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", error_code(&body));
    decode(&body)
}

/// Sets the counters the limits are judged by, as if the log held that much.
async fn set_usage(pool: &PgPool, space: Uuid, owner: Uuid, space_bytes: u64, account_bytes: u64) {
    sqlx::query("UPDATE security_spaces SET operation_bytes = $2 WHERE id = $1")
        .bind(space)
        .bind(i64::try_from(space_bytes).unwrap())
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("UPDATE users SET operation_bytes = $2 WHERE id = $1")
        .bind(owner)
        .bind(i64::try_from(account_bytes).unwrap())
        .execute(pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn append_reports_usage_and_both_limits() {
    let pool = test_pool().await;
    let api = limited_http(&pool, 10_000, 20_000).await;
    let owner = Uuid::new_v4();
    let (_, base) = operation_fixture(&pool, owner).await;

    let (status, body) = append_over_http(&api, owner, &base).await;
    assert_eq!(status, StatusCode::OK, "{}", error_code(&body));
    let response: AppendOperationResponse = decode(&body);
    assert_eq!(
        response.storage,
        StorageUsage {
            space_used_bytes: CHARGE,
            space_soft_limit_bytes: 9_000,
            space_hard_limit_bytes: 10_000,
            account_state: AccountStorageState::Ok,
            account_used_bytes: Some(CHARGE),
            account_soft_limit_bytes: Some(18_000),
            account_hard_limit_bytes: Some(20_000),
        }
    );
    // An exact retry reports the same numbers and charges nothing.
    let (status, body) = append_over_http(&api, owner, &base).await;
    assert_eq!(status, StatusCode::OK, "{}", error_code(&body));
    let retry: AppendOperationResponse = decode(&body);
    assert!(retry.duplicate);
    assert_eq!(retry.storage, response.storage);
}

#[tokio::test]
async fn list_reports_usage() {
    let pool = test_pool().await;
    let api = limited_http(&pool, 10_000, 20_000).await;
    let owner = Uuid::new_v4();
    let (_, base) = operation_fixture(&pool, owner).await;
    append_operation(&pool, owner, &base, 1_000_000, 1_000_000)
        .await
        .unwrap();
    set_usage(&pool, base.space_id, owner, 9_000, 3_000).await;

    let page = list_over_http(&api, owner, base.space_id).await;
    assert_eq!(page.operations.len(), 1);
    assert_eq!(page.storage.space_used_bytes, 9_000);
    assert_eq!(page.storage.space_soft_limit_bytes, 9_000);
    assert_eq!(page.storage.space_hard_limit_bytes, 10_000);
    assert_eq!(page.storage.account_state, AccountStorageState::Ok);
    assert_eq!(page.storage.account_used_bytes, Some(3_000));
}

#[tokio::test]
async fn space_list_reports_usage() {
    let pool = test_pool().await;
    let api = limited_http(&pool, 10_000, 20_000).await;
    let owner = Uuid::new_v4();
    let (_, base) = operation_fixture(&pool, owner).await;
    set_usage(&pool, base.space_id, owner, 400, 1_300).await;

    let (status, body) = raw(&api, owner, "GET", "/spaces".into(), Vec::new()).await;
    assert_eq!(status, StatusCode::OK, "{}", error_code(&body));
    let spaces: ListSpacesResponse = decode(&body);
    assert_eq!(spaces.spaces.len(), 1);
    let storage = spaces.spaces[0].storage;
    assert_eq!(storage.space_used_bytes, 400);
    assert_eq!(storage.space_hard_limit_bytes, 10_000);
    assert_eq!(storage.account_used_bytes, Some(1_300));
    assert_eq!(storage.account_soft_limit_bytes, Some(18_000));

    // A new space starts empty beside the account's other logs.
    let (device, new_space) = (base.author_device_id, Uuid::new_v4());
    let (status, body) = raw(
        &api,
        owner,
        "POST",
        "/spaces".into(),
        encode(&CreateSpaceRequest {
            workspace_id: None,
            space_id: new_space,
            encrypted_metadata: vec![1],
            device_key_packages: vec![DeviceKeyPackage {
                device_id: device,
                key_epoch: 1,
                encrypted_key_package: vec![1],
            }],
            encrypted_recovery_key_package: vec![2; 49],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", error_code(&body));
    let created: CreateSpaceResponse = decode(&body);
    assert_eq!(created.space.storage.space_used_bytes, 0);
    assert_eq!(created.space.storage.space_hard_limit_bytes, 10_000);
    assert_eq!(created.space.storage.account_used_bytes, Some(1_300));
}

#[tokio::test]
async fn a_member_sees_the_account_state_but_not_the_owner_numbers() {
    let pool = test_pool().await;
    let api = limited_http(&pool, 10_000, 10_000).await;
    let owner = Uuid::new_v4();
    let (_, base) = operation_fixture(&pool, owner).await;
    append_operation(&pool, owner, &base, 1_000_000, 1_000_000)
        .await
        .unwrap();
    let (member, _, _) = other_user(&pool, [21; 32]).await;
    join(&pool, base.space_id, member, "reader", "active").await;

    for (account_bytes, state) in [
        (8_999, AccountStorageState::Ok),
        (9_000, AccountStorageState::Soft),
        (10_000, AccountStorageState::Hard),
    ] {
        set_usage(&pool, base.space_id, owner, 1_000, account_bytes).await;
        let seen = list_over_http(&api, member, base.space_id).await.storage;
        assert_eq!(seen.account_state, state);
        assert_eq!(seen.space_used_bytes, 1_000);
        assert_eq!(seen.space_hard_limit_bytes, 10_000);
        assert_eq!(
            (
                seen.account_used_bytes,
                seen.account_soft_limit_bytes,
                seen.account_hard_limit_bytes
            ),
            (None, None, None),
            "a member never sees the owner's numbers"
        );
        // The wire carries no number either, not even as a null-looking value.
        let (_, body) = raw(
            &api,
            member,
            "GET",
            format!("/operations?space_id={}", base.space_id),
            Vec::new(),
        )
        .await;
        let wire: wire::Wire = decode(&body);
        assert!(wire.storage.account_used_bytes.is_none());

        let owner_sees = list_over_http(&api, owner, base.space_id).await.storage;
        assert_eq!(owner_sees.account_state, state);
        assert_eq!(owner_sees.account_used_bytes, Some(account_bytes));
        assert_eq!(owner_sees.account_hard_limit_bytes, Some(10_000));
    }
}

mod wire {
    use serde::Deserialize;
    #[derive(Deserialize)]
    pub struct Storage {
        pub account_used_bytes: Option<u64>,
    }
    #[derive(Deserialize)]
    pub struct Wire {
        pub storage: Storage,
    }
}

/// A rotation whose snapshots make the log pass a soft limit, or not.
async fn invite_rotation_at(
    space_hard: u64,
    account_hard: u64,
    space_bytes: u64,
    account_bytes: u64,
) -> (StatusCode, String, (i32, i64, i64, i64, i64), (i32, i64, i64, i64, i64)) {
    let pool = test_pool().await;
    let api = limited_http(&pool, space_hard, account_hard).await;
    let owner = Uuid::new_v4();
    let (_, base) = operation_fixture(&pool, owner).await;
    append_operation(&pool, owner, &base, 1_000_000, 1_000_000)
        .await
        .unwrap();
    set_usage(&pool, base.space_id, owner, space_bytes, account_bytes).await;
    let snapshot = snapshot_of(&base, base.stream_id, vec![3; 32]);
    let body = rotation_request_body(&base, owner, Uuid::new_v4(), 1, vec![snapshot]);
    let before = space_state(&pool, base.space_id).await;
    let (status, _, response) = send_rotation(&api, owner, base.space_id, body).await;
    let after = space_state(&pool, base.space_id).await;
    let account: i64 = sqlx::query_scalar("SELECT operation_bytes FROM users WHERE id = $1")
        .bind(owner)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        account,
        i64::try_from(account_bytes).unwrap() + i64::from(status == StatusCode::OK) * 312
    );
    (status, error_code(&response), before, after)
}

#[tokio::test]
async fn an_invite_rotation_over_the_soft_limit_is_refused() {
    // 88 % of the hard limit, and the snapshot takes the log to 91 %.
    let (status, code, before, after) = invite_rotation_at(10_000, 100_000, 8_800, 8_800).await;
    assert_eq!((status, code.as_str()), (StatusCode::TOO_MANY_REQUESTS, "quota_exceeded"));
    assert_eq!(before.0, 1);
    assert_eq!(after, before, "nothing is written");
}

#[tokio::test]
async fn an_invite_rotation_under_the_soft_limit_passes() {
    // 85 % and the snapshot takes the log to 88 %.
    let (status, code, before, after) = invite_rotation_at(10_000, 100_000, 8_500, 8_500).await;
    assert_eq!((status, code.as_str()), (StatusCode::OK, ""));
    assert_eq!((before.0, after.0), (1, 2));
    assert_eq!(after.1, 1);
    assert_eq!(after.4, i64::try_from(8_500 + SNAPSHOT_CHARGE).unwrap());
}

#[tokio::test]
async fn an_account_over_the_soft_limit_refuses_an_invite_rotation() {
    // The space is far from its limit; the owner's account is not.
    let (status, code, before, after) = invite_rotation_at(1_000_000, 10_000, 500, 8_800).await;
    assert_eq!((status, code.as_str()), (StatusCode::TOO_MANY_REQUESTS, "quota_exceeded"));
    assert_eq!(after, before, "nothing is written");
}

#[tokio::test]
async fn a_removal_rotation_over_the_hard_limit_passes() {
    let pool = test_pool().await;
    let api = limited_http(&pool, 10_000, 10_000).await;
    let owner = Uuid::new_v4();
    let (_, base) = operation_fixture(&pool, owner).await;
    append_operation(&pool, owner, &base, 1_000_000, 1_000_000)
        .await
        .unwrap();
    let (member, _, _) = other_user(&pool, [22; 32]).await;
    join(&pool, base.space_id, member, "editor", "active").await;
    // 101 % of both hard limits.
    set_usage(&pool, base.space_id, owner, 10_100, 10_100).await;
    let snapshot = snapshot_of(&base, base.stream_id, vec![3; 32]);
    let body = rotation_request_body(&base, owner, Uuid::new_v4(), 1, vec![snapshot]);
    let (status, response) = raw(
        &api,
        owner,
        "POST",
        format!("/spaces/{}/members/{member}/revoke", base.space_id),
        body,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", error_code(&response));
    assert_eq!(space_state(&pool, base.space_id).await.0, 2);
}

#[tokio::test]
async fn the_hard_limit_refuses_any_append() {
    let pool = test_pool().await;
    let api = limited_http(&pool, 10_000, 100_000).await;
    let owner = Uuid::new_v4();
    let (_, base) = operation_fixture(&pool, owner).await;
    set_usage(&pool, base.space_id, owner, 10_000 - CHARGE + 1, 10_000).await;
    let (status, body) = append_over_http(&api, owner, &base).await;
    assert_eq!(
        (status, error_code(&body).as_str()),
        (StatusCode::TOO_MANY_REQUESTS, "quota_exceeded")
    );
    // One byte less fits.
    set_usage(&pool, base.space_id, owner, 10_000 - CHARGE, 10_000).await;
    let (status, body) = append_over_http(&api, owner, &base).await;
    assert_eq!(status, StatusCode::OK, "{}", error_code(&body));
}
