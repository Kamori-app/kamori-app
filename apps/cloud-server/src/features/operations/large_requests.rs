// Large requests: admission before the body, the database re-check after it,
// body read deadlines and the rotation budget. Included by
// `operations/lock_regressions.rs` for its PostgreSQL fixtures.
use crate::features::{
    cas::dto::CasUploadRequest,
    common::{AdmittedSession, authorize_admitted},
};
use crate::platform::{config::BodyTimeouts, jwt::JwtClaims};
use axum::body::Bytes;
use futures_util::{StreamExt, stream};
use sha2::{Digest, Sha256};
use std::{convert::Infallible, time::Instant};
use tokio::sync::oneshot;

use super::rotation_bench::{
    error_code, rotation_request_body, sleeping, snapshot_of, space_state,
};

/// The longest any request of these tests may take to be answered.
const ANSWER: Duration = Duration::from_secs(20);

/// A pool for the server under test, separate from the fixture pool.
async fn server_pool() -> PgPool {
    let url = required_test_database_url();
    let pool = PgPoolOptions::new()
        .max_connections(8)
        .connect(&url)
        .await
        .unwrap();
    MIGRATOR.run(&pool).await.unwrap();
    pool
}

/// A server whose access tokens are checked against the database, like
/// production, with its own configuration.
async fn checked_api(adjust: impl FnOnce(&mut crate::platform::config::Config)) -> Http {
    let mut config = test_config();
    config.database_url = required_test_database_url();
    adjust(&mut config);
    let store = Arc::new(InMemoryStore::new(Duration::from_secs(
        config.valkey_ttl_seconds,
    )));
    let state = AppState::new(server_pool().await, config, store).expect("app state");
    assert!(state.account_state_checks_enabled);
    let app = build_router(state.clone()).expect("router");
    Http { app, state }
}

/// A server that trusts any well-signed access token, for tests that need
/// many sessions and no session rows.
async fn unchecked_api(adjust: impl FnOnce(&mut crate::platform::config::Config)) -> Http {
    let mut api = checked_api(adjust).await;
    api.state.account_state_checks_enabled = false;
    api.app = build_router(api.state.clone()).expect("router");
    api
}

/// A live refresh session of `user` bound to `device`.
async fn session_row(pool: &PgPool, user: Uuid, device: Uuid) -> Uuid {
    let session = Uuid::new_v4();
    sqlx::query("INSERT INTO refresh_tokens (id, user_id, token_hash, expires_at, device_id) VALUES ($1, $2, $3, now() + interval '1 day', $4)")
        .bind(session)
        .bind(user)
        .bind(Uuid::new_v4().as_bytes().repeat(2))
        .bind(device)
        .execute(pool)
        .await
        .unwrap();
    session
}

fn fresh_token(api: &Http, user: Uuid, session: Uuid) -> String {
    api.state
        .issue_access_token(user, &format!("oplog-{user}"), session)
        .unwrap()
}

/// An access token that passes the JWT check for about two more seconds:
/// it expired 58 s ago, and the check allows 60 s of clock skew.
fn expiring_token(user: Uuid, session: Uuid) -> String {
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    let claims = JwtClaims {
        sub: user.to_string(),
        kind: crate::platform::jwt::TokenKind::Session,
        iss: "kamori".to_string(),
        aud: "kamori-clients".to_string(),
        exp: usize::try_from(now - 58).unwrap(),
        iat: usize::try_from(now - 358).unwrap(),
        jti: Uuid::new_v4(),
        username: Some(format!("oplog-{user}")),
        session_id: Some(session),
    };
    jsonwebtoken::encode(
        &jsonwebtoken::Header::default(),
        &claims,
        &jsonwebtoken::EncodingKey::from_secret(b"test-secret").unwrap(),
    )
    .unwrap()
}

/// A body that sends its first half, tells the test that the server pulled
/// it, and sends the rest only when the test releases it.
struct Gate {
    pulled: oneshot::Receiver<()>,
    release: oneshot::Sender<()>,
}

impl Gate {
    /// Waits until the server reads the body, that is, after admission.
    async fn pulled(&mut self) {
        tokio::time::timeout(ANSWER, &mut self.pulled)
            .await
            .expect("the server must start reading the body")
            .expect("the body must be pulled");
    }

    fn release(self) {
        let _ = self.release.send(());
    }
}

fn gated(body: Vec<u8>) -> (Body, Gate) {
    let (pulled_tx, pulled) = oneshot::channel();
    let (release, release_rx) = oneshot::channel::<()>();
    let split = body.len() / 2;
    let rest = Bytes::copy_from_slice(&body[split..]);
    let first = Bytes::copy_from_slice(&body[..split]);
    let stream = stream::once(async move {
        let _ = pulled_tx.send(());
        Ok::<_, Infallible>(first)
    })
    .chain(stream::once(async move {
        let _ = release_rx.await;
        Ok::<_, Infallible>(rest)
    }));
    (Body::from_stream(stream), Gate { pulled, release })
}

/// A body that sends its first half and then nothing, ever.
fn stalled(body: Vec<u8>) -> (Body, Gate) {
    let (pulled_tx, pulled) = oneshot::channel();
    let (release, _release_rx) = oneshot::channel::<()>();
    let first = Bytes::copy_from_slice(&body[..body.len() / 2]);
    let stream = stream::once(async move {
        let _ = pulled_tx.send(());
        Ok::<_, Infallible>(first)
    })
    .chain(stream::pending());
    (Body::from_stream(stream), Gate { pulled, release })
}

/// A body that sends `body` in `parts` equal pieces, `every` apart.
fn trickled(body: Vec<u8>, parts: usize, every: Duration) -> Body {
    let size = body.len().div_ceil(parts);
    let chunks: Vec<Bytes> = body.chunks(size).map(Bytes::copy_from_slice).collect();
    Body::from_stream(stream::iter(chunks).then(move |chunk| async move {
        tokio::time::sleep(every).await;
        Ok::<_, Infallible>(chunk)
    }))
}

/// A body of one byte every `every`, for ever.
fn endless_trickle(every: Duration) -> Body {
    Body::from_stream(stream::repeat(()).then(move |()| async move {
        tokio::time::sleep(every).await;
        Ok::<_, Infallible>(Bytes::from_static(&[0]))
    }))
}

type Answer = (StatusCode, axum::http::HeaderMap, Vec<u8>);

/// Sends a request in its own task, so the test can act while the body flows.
fn send(
    api: &Http,
    uri: String,
    token: &str,
    length: usize,
    body: Body,
) -> tokio::task::JoinHandle<Answer> {
    let request = Request::builder()
        .method("POST")
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/msgpack")
        .header(header::ACCEPT, "application/msgpack")
        .header(header::CONTENT_LENGTH, length)
        .body(body)
        .unwrap();
    let app = api.app.clone();
    tokio::spawn(async move {
        let response = app.oneshot(request).await.unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
        (status, headers, bytes.to_vec())
    })
}

async fn answer(request: tokio::task::JoinHandle<Answer>) -> Answer {
    tokio::time::timeout(ANSWER, request)
        .await
        .expect("the request must be answered")
        .unwrap()
}

fn append_body(envelope: &OperationEnvelopeV1) -> Vec<u8> {
    let mut body = Vec::new();
    AppendOperationRequest {
        envelope: envelope.clone(),
    }
    .serialize(
        &mut rmp_serde::Serializer::new(&mut body)
            .with_struct_map()
            .with_human_readable(),
    )
    .unwrap();
    body
}

fn blob_body() -> (Uuid, Vec<u8>) {
    let data = vec![5_u8; 1024 * 1024];
    let blob_id = Uuid::new_v4();
    let mut body = Vec::new();
    CasUploadRequest {
        blob_id,
        ciphertext_sha256: Sha256::digest(&data).to_vec(),
        size_padded: data.len() as u64,
        data,
    }
    .serialize(
        &mut rmp_serde::Serializer::new(&mut body)
            .with_struct_map()
            .with_human_readable(),
    )
    .unwrap();
    (blob_id, body)
}

/// A space with one accepted operation, a rotation body for it and a live
/// session of its owner's device.
struct Fixture {
    workspace: Uuid,
    owner: Uuid,
    base: OperationEnvelopeV1,
    session: Uuid,
}

impl Fixture {
    async fn new(pool: &PgPool) -> Self {
        let owner = Uuid::new_v4();
        let (workspace, base) = operation_fixture(pool, owner).await;
        append_operation(pool, owner, &base, 1_000_000, 1_000_000)
            .await
            .unwrap();
        let session = session_row(pool, owner, base.author_device_id).await;
        Self {
            workspace,
            owner,
            base,
            session,
        }
    }

    fn space(&self) -> Uuid {
        self.base.space_id
    }

    fn rotation_body(&self) -> Vec<u8> {
        let snapshot = snapshot_of(&self.base, self.base.stream_id, vec![3; 32]);
        rotation_request_body(&self.base, self.owner, Uuid::new_v4(), 1, vec![snapshot])
    }

    fn rotation_uri(&self) -> String {
        format!("/spaces/{}/rotate-key", self.space())
    }

    /// A new operation of the owner's device.
    fn operation(&self) -> OperationEnvelopeV1 {
        authored(
            &self.base,
            self.base.author_device_id,
            &SigningKey::from_bytes(&[17; 32]),
        )
    }

    async fn remove(&self, pool: &PgPool) {
        remove_fixture(pool, self.workspace, self.owner).await;
    }
}

async fn operation_count(pool: &PgPool, space: Uuid) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM operation_log WHERE space_id=$1")
        .bind(space)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn blob_count(pool: &PgPool, space: Uuid) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM space_blobs WHERE space_id=$1")
        .bind(space)
        .fetch_one(pool)
        .await
        .unwrap()
}

// --- Key rotation -----------------------------------------------------------

#[tokio::test]
async fn a_rotation_whose_token_expires_mid_upload_succeeds() {
    let pool = test_pool().await;
    let api = checked_api(|_| {}).await;
    let fixture = Fixture::new(&pool).await;
    let body = fixture.rotation_body();
    let length = body.len();
    let (body, mut gate) = gated(body);
    let token = expiring_token(fixture.owner, fixture.session);
    let request = send(&api, fixture.rotation_uri(), &token, length, body);
    gate.pulled().await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    gate.release();
    let (status, _, response) = answer(request).await;
    let state = space_state(&pool, fixture.space()).await;
    fixture.remove(&pool).await;

    assert_eq!(status, StatusCode::OK, "{}", error_code(&response));
    assert_eq!(state.0, 2, "the rotation must be committed");
}

/// Runs a rotation whose upload pauses while `change` runs, and checks that
/// it is refused with `expected` and that nothing of it is written.
async fn rotation_after_mid_upload_change(change: &str, bind_session: bool, expected: (u16, &str)) {
    let pool = test_pool().await;
    let api = checked_api(|_| {}).await;
    let fixture = Fixture::new(&pool).await;
    let before = space_state(&pool, fixture.space()).await;
    let body = fixture.rotation_body();
    let length = body.len();
    let (body, mut gate) = gated(body);
    let token = fresh_token(&api, fixture.owner, fixture.session);
    let request = send(&api, fixture.rotation_uri(), &token, length, body);
    gate.pulled().await;
    let target = if bind_session {
        fixture.session
    } else {
        fixture.base.author_device_id
    };
    let changed = sqlx::query(sqlx::AssertSqlSafe(change.to_string()))
        .bind(target)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(changed.rows_affected(), 1);
    gate.release();
    let (status, _, response) = answer(request).await;
    let after = space_state(&pool, fixture.space()).await;
    fixture.remove(&pool).await;

    assert_eq!(
        (status.as_u16(), error_code(&response).as_str()),
        expected
    );
    assert_eq!(after, before, "nothing of the rotation may be written");
}

#[tokio::test]
async fn a_rotation_whose_session_is_revoked_mid_upload_is_refused() {
    rotation_after_mid_upload_change(
        "UPDATE refresh_tokens SET revoked_at=now() WHERE id=$1",
        true,
        (401, "unauthenticated"),
    )
    .await;
}

#[tokio::test]
async fn a_rotation_whose_device_is_revoked_mid_upload_is_refused() {
    rotation_after_mid_upload_change(
        "UPDATE devices SET status='revoked', revoked_at=now() WHERE id=$1",
        false,
        (401, "unauthenticated"),
    )
    .await;
}

#[tokio::test]
async fn a_membership_change_mid_upload_is_refused() {
    rotation_after_mid_upload_change(
        "UPDATE security_space_members SET status='revoked' WHERE user_id=(SELECT user_id FROM devices WHERE id=$1)",
        false,
        (403, "forbidden"),
    )
    .await;
}

// --- Appends and blob uploads -----------------------------------------------

#[tokio::test]
async fn an_append_whose_token_expires_mid_upload_succeeds() {
    let pool = test_pool().await;
    let api = checked_api(|_| {}).await;
    let fixture = Fixture::new(&pool).await;
    let body = append_body(&fixture.operation());
    let length = body.len();
    let (body, mut gate) = gated(body);
    let token = expiring_token(fixture.owner, fixture.session);
    let request = send(&api, "/operations".to_string(), &token, length, body);
    gate.pulled().await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    gate.release();
    let (status, _, response) = answer(request).await;
    let operations = operation_count(&pool, fixture.space()).await;
    fixture.remove(&pool).await;

    assert_eq!(status, StatusCode::OK, "{}", error_code(&response));
    assert_eq!(operations, 2);
}

#[tokio::test]
async fn a_blob_upload_whose_token_expires_mid_upload_succeeds() {
    let pool = test_pool().await;
    let api = checked_api(|_| {}).await;
    let fixture = Fixture::new(&pool).await;
    let (_, body) = blob_body();
    let length = body.len();
    let (body, mut gate) = gated(body);
    let token = expiring_token(fixture.owner, fixture.session);
    let request = send(
        &api,
        format!("/spaces/{}/blobs", fixture.space()),
        &token,
        length,
        body,
    );
    gate.pulled().await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    gate.release();
    let (status, _, response) = answer(request).await;
    let blobs = blob_count(&pool, fixture.space()).await;
    fixture.remove(&pool).await;

    assert_eq!(status, StatusCode::OK, "{}", error_code(&response));
    assert_eq!(blobs, 1);
}

/// The large routes refuse a request that did not pass the request guard,
/// even with a valid access token.
#[tokio::test]
async fn a_large_route_without_admission_is_refused() {
    let pool = test_pool().await;
    let api = checked_api(|_| {}).await;
    let fixture = Fixture::new(&pool).await;
    let unguarded = axum::Router::new()
        .merge(crate::features::operations::router::router())
        .merge(crate::features::cas::router::router())
        .merge(crate::features::spaces::router::router())
        .with_state(api.state.clone());
    let unguarded = Http {
        app: unguarded,
        state: api.state.clone(),
    };
    let (_, blob) = blob_body();
    let (member, _, _) = other_user(&pool, [41; 32]).await;
    join(&pool, fixture.space(), member, "editor", "active").await;
    let mut answers = Vec::new();
    for (uri, body) in [
        ("/operations".to_string(), append_body(&fixture.operation())),
        (format!("/spaces/{}/blobs", fixture.space()), blob),
        (fixture.rotation_uri(), fixture.rotation_body()),
        (
            format!("/spaces/{}/members/{member}/revoke", fixture.space()),
            fixture.rotation_body(),
        ),
    ] {
        let token = fresh_token(&api, fixture.owner, fixture.session);
        let length = body.len();
        let (status, _, response) =
            answer(send(&unguarded, uri.clone(), &token, length, Body::from(body))).await;
        answers.push((uri, status.as_u16(), error_code(&response)));
    }
    let operations = operation_count(&pool, fixture.space()).await;
    let blobs = blob_count(&pool, fixture.space()).await;
    sqlx::query("DELETE FROM users WHERE id=$1")
        .bind(member)
        .execute(&pool)
        .await
        .unwrap();
    fixture.remove(&pool).await;

    for (uri, status, code) in answers {
        assert_eq!(
            (status, code.as_str()),
            (401, "unauthenticated"),
            "{uri} must refuse a request without admission"
        );
    }
    assert_eq!((operations, blobs), (1, 0));
}

#[tokio::test]
async fn an_expired_session_row_is_refused_after_upload() {
    let pool = test_pool().await;
    let api = checked_api(|_| {}).await;
    let fixture = Fixture::new(&pool).await;
    let body = append_body(&fixture.operation());
    let length = body.len();
    let (body, mut gate) = gated(body);
    let token = fresh_token(&api, fixture.owner, fixture.session);
    let request = send(&api, "/operations".to_string(), &token, length, body);
    gate.pulled().await;
    sqlx::query("UPDATE refresh_tokens SET expires_at=now() - interval '1 second' WHERE id=$1")
        .bind(fixture.session)
        .execute(&pool)
        .await
        .unwrap();
    gate.release();
    let (status, _, response) = answer(request).await;
    let recheck = authorize_admitted(
        &api.state,
        &AdmittedSession {
            user_id: fixture.owner,
            session_id: fixture.session,
            device_id: Some(fixture.base.author_device_id),
        },
    )
    .await;
    let operations = operation_count(&pool, fixture.space()).await;
    fixture.remove(&pool).await;

    assert_eq!(
        (status.as_u16(), error_code(&response).as_str()),
        (401, "unauthenticated")
    );
    assert_eq!(operations, 1);
    let refusal = recheck.expect_err("an expired session row must be refused");
    assert_eq!(refusal.0, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn an_oversized_body_is_413() {
    let pool = test_pool().await;
    let api = checked_api(|_| {}).await;
    let fixture = Fixture::new(&pool).await;
    // Above every large route's limit and below the process budget.
    let body = vec![0_u8; 27 * 1024 * 1024];
    let length = body.len();
    let token = fresh_token(&api, fixture.owner, fixture.session);
    let (status, _, response) = answer(send(
        &api,
        "/operations".to_string(),
        &token,
        length,
        Body::from(body),
    ))
    .await;
    fixture.remove(&pool).await;

    assert_eq!(
        (status.as_u16(), error_code(&response).as_str()),
        (413, "payload_too_large")
    );
}

/// A declared length above the route's own limit is refused before any
/// slot, permit or body byte, so it cannot hold the process's byte budget;
/// a large request beside it is admitted as usual.
#[tokio::test]
async fn a_declared_length_over_the_route_limit_is_refused_at_once() {
    let pool = test_pool().await;
    // Long timeouts: a refusal that waited for the body would hang here.
    let api = unchecked_api(patient).await;
    let fixture = Fixture::new(&pool).await;
    let all_permits = api.state.request_byte_semaphore.available_permits();

    // A legitimate append, paused mid-body, holds one byte permit.
    let body = append_body(&fixture.operation());
    let length = body.len();
    let (body, mut gate) = gated(body);
    let append = send(
        &api,
        "/operations".to_string(),
        &fresh_token(&api, fixture.owner, Uuid::new_v4()),
        length,
        body,
    );
    gate.pulled().await;

    let mut refusals = Vec::new();
    for (uri, declared) in [
        // The whole process budget, as one request.
        ("/operations".to_string(), api.state.config.max_inflight_request_bytes),
        // Just above each route's own limit.
        (
            "/operations".to_string(),
            crate::features::operations::router::APPEND_BODY_LIMIT as u64 + 1,
        ),
        (
            format!("/spaces/{}/blobs", fixture.space()),
            crate::features::cas::router::UPLOAD_BODY_LIMIT as u64 + 1,
        ),
        (
            fixture.rotation_uri(),
            crate::features::spaces::router::ROTATION_BODY_LIMIT as u64 + 1,
        ),
    ] {
        let (never, _gate) = stalled(vec![0; 2]);
        let started = Instant::now();
        let refusal = tokio::time::timeout(
            Duration::from_secs(5),
            send(
                &api,
                uri.clone(),
                &fresh_token(&api, fixture.owner, Uuid::new_v4()),
                usize::try_from(declared).unwrap(),
                never,
            ),
        )
        .await;
        refusals.push((uri, declared, refusal, started.elapsed()));
    }
    let free_beside_append = api.state.request_byte_semaphore.available_permits();
    let rotation_slots = api.state.rotation_semaphore.available_permits();
    gate.release();
    let append = answer(append).await;
    let operations = operation_count(&pool, fixture.space()).await;
    fixture.remove(&pool).await;

    for (uri, declared, refusal, elapsed) in refusals {
        let (status, _, response) = refusal
            .unwrap_or_else(|_| panic!("{uri} declaring {declared} must be refused at once"))
            .unwrap();
        assert_eq!(
            (status.as_u16(), error_code(&response).as_str()),
            (413, "payload_too_large"),
            "{uri} declaring {declared} after {elapsed:?}"
        );
    }
    assert_eq!(free_beside_append, all_permits - 1, "no refusal took byte permits");
    assert_eq!(rotation_slots, 2, "no refusal took a rotation slot");
    assert_eq!(append.0, StatusCode::OK, "{}", error_code(&append.2));
    assert_eq!(operations, 2);
}

/// A write whose upload pauses while `change` runs on `target`.
async fn write_after_mid_upload_change(
    blob: bool,
    change: &str,
    target: fn(&Fixture) -> Uuid,
    expected: (u16, &str),
) {
    let pool = test_pool().await;
    let api = checked_api(|_| {}).await;
    let fixture = Fixture::new(&pool).await;
    let (uri, body) = if blob {
        (format!("/spaces/{}/blobs", fixture.space()), blob_body().1)
    } else {
        ("/operations".to_string(), append_body(&fixture.operation()))
    };
    let length = body.len();
    let (body, mut gate) = gated(body);
    let token = fresh_token(&api, fixture.owner, fixture.session);
    let request = send(&api, uri, &token, length, body);
    gate.pulled().await;
    let changed = sqlx::query(sqlx::AssertSqlSafe(change.to_string()))
        .bind(target(&fixture))
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(changed.rows_affected(), 1);
    gate.release();
    let (status, _, response) = answer(request).await;
    let written = (
        operation_count(&pool, fixture.space()).await,
        blob_count(&pool, fixture.space()).await,
    );
    fixture.remove(&pool).await;

    assert_eq!(
        (status.as_u16(), error_code(&response).as_str()),
        expected
    );
    assert_eq!(written, (1, 0), "nothing may be written");
}

const REVOKE_SESSION: &str = "UPDATE refresh_tokens SET revoked_at=now() WHERE id=$1";
const REVOKE_DEVICE: &str = "UPDATE devices SET status='revoked', revoked_at=now() WHERE id=$1";
const DEMOTE: &str = "UPDATE security_space_members SET role='reader' WHERE space_id=$1";

fn session_of(fixture: &Fixture) -> Uuid {
    fixture.session
}

fn device_of(fixture: &Fixture) -> Uuid {
    fixture.base.author_device_id
}

fn space_of(fixture: &Fixture) -> Uuid {
    fixture.space()
}

#[tokio::test]
async fn an_append_whose_device_is_revoked_mid_upload_is_refused() {
    write_after_mid_upload_change(false, REVOKE_DEVICE, device_of, (401, "unauthenticated")).await;
}

#[tokio::test]
async fn an_append_after_a_demotion_mid_upload_is_read_only() {
    write_after_mid_upload_change(false, DEMOTE, space_of, (403, "space_read_only")).await;
}

#[tokio::test]
async fn an_append_whose_session_is_revoked_mid_upload_is_refused() {
    write_after_mid_upload_change(false, REVOKE_SESSION, session_of, (401, "unauthenticated"))
        .await;
}

#[tokio::test]
async fn a_blob_upload_whose_session_is_revoked_mid_upload_is_refused() {
    write_after_mid_upload_change(true, REVOKE_SESSION, session_of, (401, "unauthenticated")).await;
}

#[tokio::test]
async fn a_blob_upload_whose_device_is_revoked_mid_upload_is_refused() {
    write_after_mid_upload_change(true, REVOKE_DEVICE, device_of, (401, "unauthenticated")).await;
}

#[tokio::test]
async fn a_blob_upload_after_a_demotion_mid_upload_is_refused() {
    write_after_mid_upload_change(true, DEMOTE, space_of, (403, "forbidden")).await;
}

// --- Rotation budget ---------------------------------------------------------

/// Bodies that hang here must not be cut by the idle timeout first.
fn patient(config: &mut crate::platform::config::Config) {
    config.body_timeouts = BodyTimeouts {
        idle: Duration::from_secs(600),
        small_total: Duration::from_secs(600),
        max_total: Duration::from_secs(600),
    };
}

fn assert_busy(answer: &Answer, what: &str) {
    assert_eq!(
        (answer.0, error_code(&answer.2).as_str()),
        (StatusCode::SERVICE_UNAVAILABLE, "server_busy"),
        "{what}"
    );
    assert_eq!(
        answer
            .1
            .get(header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok()),
        Some("5"),
        "{what}"
    );
}

/// A rotation whose body is still arriving holds no rotation slot and no
/// session mark: two slow bodies do not keep a complete rotation out, and an
/// append of another space is not busy beside them.
#[tokio::test]
async fn slow_rotation_bodies_do_not_block_a_complete_rotation() {
    let pool = test_pool().await;
    let api = unchecked_api(patient).await;
    assert_eq!(api.state.config.max_concurrent_rotations, 2);
    let fixture = Fixture::new(&pool).await;
    let neighbour = Fixture::new(&pool).await;
    let owner = fixture.owner;
    let length = fixture.rotation_body().len();

    // Two rotations of two sessions hang on their bodies.
    let mut slow = Vec::new();
    for _ in 0..2 {
        let (body, mut gate) = stalled(fixture.rotation_body());
        slow.push(send(
            &api,
            fixture.rotation_uri(),
            &fresh_token(&api, owner, Uuid::new_v4()),
            length,
            body,
        ));
        gate.pulled().await;
    }
    let free_slots = api.state.rotation_semaphore.available_permits();
    let marked = api.state.active_rotation_sessions.lock().unwrap().len();
    let append_body = append_body(&neighbour.operation());
    let append = answer(send(
        &api,
        "/operations".to_string(),
        &fresh_token(&api, neighbour.owner, Uuid::new_v4()),
        append_body.len(),
        Body::from(append_body),
    ))
    .await;
    // A third rotation whose body is complete is committed beside them.
    let third = answer(send(
        &api,
        fixture.rotation_uri(),
        &fresh_token(&api, owner, Uuid::new_v4()),
        length,
        Body::from(fixture.rotation_body()),
    ))
    .await;
    for request in &slow {
        request.abort();
    }
    for request in slow {
        let _ = request.await;
    }
    let epoch = space_state(&pool, fixture.space()).await.0;
    fixture.remove(&pool).await;
    neighbour.remove(&pool).await;

    assert_eq!(free_slots, 2, "a body being read holds no rotation slot");
    assert_eq!(marked, 0, "a body being read marks no session");
    assert_eq!(append.0, StatusCode::OK, "{}", error_code(&append.2));
    assert_eq!(third.0, StatusCode::OK, "{}", error_code(&third.2));
    assert_eq!(epoch, 2, "the complete rotation is committed");
}

/// A rotation dropped while its body arrives gives back its session's and
/// account's places and the process's budgets; it never held a slot.
#[tokio::test]
async fn a_rotation_dropped_mid_body_frees_its_shares() {
    let pool = test_pool().await;
    let api = unchecked_api(patient).await;
    let fixture = Fixture::new(&pool).await;
    let all_bytes = api.state.request_byte_semaphore.available_permits();
    let all_large = api.state.large_request_semaphore.available_permits();
    let length = fixture.rotation_body().len();
    let (body, mut gate) = stalled(fixture.rotation_body());
    let dropped = send(
        &api,
        fixture.rotation_uri(),
        &fresh_token(&api, fixture.owner, Uuid::new_v4()),
        length,
        body,
    );
    gate.pulled().await;
    let shares_while_held = api.state.large_request_shares.tracked();
    let slots_while_held = api.state.rotation_semaphore.available_permits();

    // The client goes away: the request's future is dropped mid-body.
    dropped.abort();
    let _ = dropped.await;
    let shares_after = api.state.large_request_shares.tracked();
    let budgets_after = (
        api.state.request_byte_semaphore.available_permits(),
        api.state.large_request_semaphore.available_permits(),
    );
    fixture.remove(&pool).await;

    assert_eq!(shares_while_held, (1, 1), "the session and account hold a place");
    assert_eq!(slots_while_held, 2, "a body being read holds no rotation slot");
    assert_eq!(shares_after, (0, 0), "a dropped rotation frees its places");
    assert_eq!(budgets_after, (all_bytes, all_large));
}

/// Stops every rotation of `pool`'s schema right after its epoch row, inside
/// its transaction, until `rotation_gate` gets a row.
async fn gate_rotations(pool: &PgPool) {
    sqlx::raw_sql(
        r#"
        CREATE TABLE rotation_gate (opened BOOLEAN NOT NULL);
        CREATE FUNCTION hold_rotation() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN
            WHILE NOT EXISTS (SELECT 1 FROM rotation_gate) LOOP
                PERFORM pg_sleep(0.01);
            END LOOP;
            RETURN NULL;
        END;
        $$;
        CREATE TRIGGER hold_rotation AFTER INSERT ON security_space_epochs
        FOR EACH ROW EXECUTE FUNCTION hold_rotation();
        "#,
    )
    .execute(pool)
    .await
    .unwrap();
}

async fn open_rotation_gate(pool: &PgPool) {
    sqlx::query("INSERT INTO rotation_gate VALUES (true)")
        .execute(pool)
        .await
        .unwrap();
}

/// Waits until `count` backends of `label` sleep at the rotation gate.
async fn asleep_at_gate(pool: &PgPool, label: &str, count: i64) {
    tokio::time::timeout(ANSWER, async {
        loop {
            let asleep: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_stat_activity WHERE application_name = $1 AND wait_event = 'PgSleep'",
            )
            .bind(label)
            .fetch_one(pool)
            .await
            .unwrap();
            if asleep >= count {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{count} rotations of {label} must reach the gate"));
}

/// A space of its own owner with one operation, and that owner's rotation
/// body for it.
async fn rotation_space(pool: &PgPool) -> (Uuid, Uuid, Vec<u8>) {
    let owner = Uuid::new_v4();
    let (_, base) = operation_fixture(pool, owner).await;
    append_operation(pool, owner, &base, 1_000_000, 1_000_000)
        .await
        .unwrap();
    let snapshot = snapshot_of(&base, base.stream_id, vec![3; 32]);
    let body = rotation_request_body(&base, owner, Uuid::new_v4(), 1, vec![snapshot]);
    (owner, base.space_id, body)
}

/// A rotation dropped inside its transaction gives back its slot and its
/// session's mark at once; the same session's retry then goes through.
/// (Protective: the slot was held through the transaction before too.)
#[tokio::test]
async fn a_rotation_dropped_in_its_transaction_frees_its_slot() {
    let (admin, pool, schema) = admission_database().await;
    gate_rotations(&pool).await;
    let (owner, space, body) = rotation_space(&pool).await;
    let label = format!("dropped-in-transaction-{owner}");
    let server = admission_pool(&schema, &label, 4).await;
    let api = http(&server).await;
    let session = Uuid::new_v4();
    let uri = format!("/spaces/{space}/rotate-key");

    let dropped = send(
        &api,
        uri.clone(),
        &fresh_token(&api, owner, session),
        body.len(),
        Body::from(body.clone()),
    );
    asleep_at_gate(&pool, &label, 1).await;
    let held = api
        .state
        .active_rotation_sessions
        .lock()
        .unwrap()
        .contains(&session);
    let free_while_held = api.state.rotation_semaphore.available_permits();
    dropped.abort();
    let _ = dropped.await;
    let held_after_drop = api
        .state
        .active_rotation_sessions
        .lock()
        .unwrap()
        .contains(&session);
    let free_after_drop = api.state.rotation_semaphore.available_permits();
    open_rotation_gate(&pool).await;
    let retried = answer(send(
        &api,
        uri,
        &fresh_token(&api, owner, session),
        body.len(),
        Body::from(body),
    ))
    .await;
    let epoch: i32 = sqlx::query_scalar("SELECT current_key_epoch FROM security_spaces WHERE id=$1")
        .bind(space)
        .fetch_one(&pool)
        .await
        .unwrap();
    server.close().await;
    drop_admission_database(&admin, pool, &schema).await;

    assert!(held, "the session is marked during the transaction");
    assert_eq!(free_while_held, 1);
    assert!(!held_after_drop, "a dropped rotation frees its session");
    assert_eq!(free_after_drop, 2, "a dropped rotation frees its slot");
    assert_eq!(retried.0, StatusCode::OK, "{}", error_code(&retried.2));
    assert_eq!(epoch, 2);
}

/// A rotation whose body has arrived waits for a slot while both are taken,
/// instead of being refused at once after its upload.
#[tokio::test]
async fn a_complete_rotation_waits_for_a_free_slot() {
    let (admin, pool, schema) = admission_database().await;
    gate_rotations(&pool).await;
    let label = format!("slot-wait-{}", Uuid::new_v4());
    let server = admission_pool(&schema, &label, 6).await;
    let api = http(&server).await;
    let mut held = Vec::new();
    for _ in 0..2 {
        let (owner, space, body) = rotation_space(&pool).await;
        held.push(send(
            &api,
            format!("/spaces/{space}/rotate-key"),
            &fresh_token(&api, owner, Uuid::new_v4()),
            body.len(),
            Body::from(body),
        ));
    }
    asleep_at_gate(&pool, &label, 2).await;
    let free_while_held = api.state.rotation_semaphore.available_permits();
    let (owner, space, body) = rotation_space(&pool).await;
    let mut waiting = send(
        &api,
        format!("/spaces/{space}/rotate-key"),
        &fresh_token(&api, owner, Uuid::new_v4()),
        body.len(),
        Body::from(body),
    );
    // Still unanswered after a second: it waits for a slot.
    let early = tokio::time::timeout(Duration::from_secs(1), &mut waiting).await;
    open_rotation_gate(&pool).await;
    let (early, waited) = match early {
        Ok(answered) => {
            let answered = answered.unwrap();
            (Some((answered.0, error_code(&answered.2))), answered)
        }
        Err(_) => (None, answer(waiting).await),
    };
    for request in held {
        let held = answer(request).await;
        assert_eq!(held.0, StatusCode::OK, "{}", error_code(&held.2));
    }
    server.close().await;
    drop_admission_database(&admin, pool, &schema).await;

    assert_eq!(free_while_held, 0);
    assert_eq!(early, None, "a complete rotation waits for a slot");
    assert_eq!(waited.0, StatusCode::OK, "{}", error_code(&waited.2));
}

/// A rotation keeps its slot and its session's mark for its whole request,
/// including its transaction, not only while its body is read.
#[tokio::test]
async fn a_rotation_keeps_its_slot_through_its_transaction() {
    let (admin, pool, schema) = admission_database().await;
    // The rotation stops right after its epoch row, inside its transaction,
    // until the gate opens.
    sqlx::raw_sql(
        r#"
        CREATE TABLE rotation_gate (opened BOOLEAN NOT NULL);
        CREATE FUNCTION hold_rotation() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN
            WHILE NOT EXISTS (SELECT 1 FROM rotation_gate) LOOP
                PERFORM pg_sleep(0.01);
            END LOOP;
            RETURN NULL;
        END;
        $$;
        CREATE TRIGGER hold_rotation AFTER INSERT ON security_space_epochs
        FOR EACH ROW EXECUTE FUNCTION hold_rotation();
        "#,
    )
    .execute(&pool)
    .await
    .unwrap();
    let owner = Uuid::new_v4();
    let (_, base) = operation_fixture(&pool, owner).await;
    append_operation(&pool, owner, &base, 1_000_000, 1_000_000)
        .await
        .unwrap();
    let space = base.space_id;
    let snapshot = snapshot_of(&base, base.stream_id, vec![3; 32]);
    let body = rotation_request_body(&base, owner, Uuid::new_v4(), 1, vec![snapshot]);
    let label = format!("slot-through-transaction-{owner}");
    let server = admission_pool(&schema, &label, 4).await;
    let api = http(&server).await;
    let session = Uuid::new_v4();
    let uri = format!("/spaces/{space}/rotate-key");

    let first = send(
        &api,
        uri.clone(),
        &fresh_token(&api, owner, session),
        body.len(),
        Body::from(body.clone()),
    );
    sleeping(&pool, &label).await;
    let held = api
        .state
        .active_rotation_sessions
        .lock()
        .unwrap()
        .contains(&session);
    let free = api.state.rotation_semaphore.available_permits();
    let same_session = answer(send(
        &api,
        uri,
        &fresh_token(&api, owner, session),
        body.len(),
        Body::from(body),
    ))
    .await;
    sqlx::query("INSERT INTO rotation_gate VALUES (true)")
        .execute(&pool)
        .await
        .unwrap();
    let first = answer(first).await;
    let held_after = api
        .state
        .active_rotation_sessions
        .lock()
        .unwrap()
        .contains(&session);
    let free_after = api.state.rotation_semaphore.available_permits();
    server.close().await;
    drop_admission_database(&admin, pool, &schema).await;

    assert!(held, "the session stays marked during the transaction");
    assert_eq!(free, 1, "the slot stays taken during the transaction");
    assert_busy(&same_session, "the same session during the transaction");
    assert_eq!(
        rmp_serde::from_slice::<ErrorResponse>(&same_session.2)
            .unwrap()
            .message,
        "a key rotation of this session is already in progress"
    );
    assert_eq!(first.0, StatusCode::OK, "{}", error_code(&first.2));
    assert!(!held_after, "a finished rotation frees its session");
    assert_eq!(free_after, 2, "a finished rotation frees its slot");
}

// --- Per-principal shares ----------------------------------------------------

/// A request whose body hangs; the test waits until the server reads it,
/// that is, until it was admitted.
async fn admitted(
    api: &Http,
    uri: String,
    token: &str,
    length: usize,
) -> tokio::task::JoinHandle<Answer> {
    let (body, mut gate) = stalled(vec![0; 2]);
    let request = send(api, uri, token, length, body);
    gate.pulled().await;
    request
}

/// A request that must be refused before its body: it is answered within
/// 5 s although its body never arrives and the deadlines are long.
async fn refused_at_once(api: &Http, uri: String, token: &str, length: usize, what: &str) -> Answer {
    let (body, _gate) = stalled(vec![0; 2]);
    tokio::time::timeout(Duration::from_secs(5), send(api, uri, token, length, body))
        .await
        .unwrap_or_else(|_| panic!("{what} must be refused before its body"))
        .unwrap()
}

/// One session holds at most two large requests and one account at most
/// eight; the rest of the process's slots stay free for others.
#[tokio::test]
async fn one_session_cannot_hold_every_large_slot() {
    let pool = test_pool().await;
    let api = unchecked_api(patient).await;
    let fixture = Fixture::new(&pool).await;
    let owner = fixture.owner;
    let append = append_body(&fixture.operation()).len();
    let session = Uuid::new_v4();
    let token = fresh_token(&api, owner, session);
    let mut held = Vec::new();
    for _ in 0..2 {
        held.push(admitted(&api, "/operations".to_string(), &token, append).await);
    }
    let third_of_session =
        refused_at_once(&api, "/operations".to_string(), &token, append, "a third request of one session").await;

    // Three more sessions of the same account: eight requests in all.
    for _ in 0..3 {
        let token = fresh_token(&api, owner, Uuid::new_v4());
        for _ in 0..2 {
            held.push(admitted(&api, "/operations".to_string(), &token, append).await);
        }
    }
    let ninth_of_account = refused_at_once(
        &api,
        "/operations".to_string(),
        &fresh_token(&api, owner, Uuid::new_v4()),
        append,
        "a ninth request of one account",
    )
    .await;
    // Another account is admitted beside them.
    let (other, _, _) = other_user(&pool, [43; 32]).await;
    held.push(
        admitted(
            &api,
            "/operations".to_string(),
            &fresh_token(&api, other, Uuid::new_v4()),
            append,
        )
        .await,
    );
    let free_slots = api.state.large_request_semaphore.available_permits();
    for request in &held {
        request.abort();
    }
    for request in held {
        let _ = request.await;
    }
    let free_after = api.state.large_request_semaphore.available_permits();
    sqlx::query("DELETE FROM users WHERE id=$1")
        .bind(other)
        .execute(&pool)
        .await
        .unwrap();
    fixture.remove(&pool).await;

    assert_busy(&third_of_session, "a third large request of one session");
    assert_busy(&ninth_of_account, "a ninth large request of one account");
    assert_eq!(
        free_slots,
        usize::try_from(api.state.config.max_concurrent_large_requests).unwrap() - 9
    );
    assert_eq!(
        free_after,
        usize::try_from(api.state.config.max_concurrent_large_requests).unwrap(),
        "dropped requests free their slots"
    );
}

/// One account's declared bodies may hold at most 40 MiB of the process's
/// byte budget: a rotation body and room for appends, not a second rotation.
#[tokio::test]
async fn one_account_cannot_hold_the_byte_budget() {
    let pool = test_pool().await;
    let api = unchecked_api(patient).await;
    let fixture = Fixture::new(&pool).await;
    let owner = fixture.owner;
    let all_permits = api.state.request_byte_semaphore.available_permits();
    let rotation = crate::features::spaces::router::ROTATION_BODY_LIMIT;

    let held_rotation = admitted(
        &api,
        fixture.rotation_uri(),
        &fresh_token(&api, owner, Uuid::new_v4()),
        rotation,
    )
    .await;
    // 32 MiB + 9 MiB is over the account's 40 MiB.
    let blob = refused_at_once(
        &api,
        format!("/spaces/{}/blobs", fixture.space()),
        &fresh_token(&api, owner, Uuid::new_v4()),
        9 * 1024 * 1024,
        "a blob beside the account's rotation",
    )
    .await;
    // An append still fits beside the rotation.
    let body = append_body(&fixture.operation());
    let append = answer(send(
        &api,
        "/operations".to_string(),
        &fresh_token(&api, owner, Uuid::new_v4()),
        body.len(),
        Body::from(body),
    ))
    .await;
    // Another account's rotation is admitted beside the first.
    let (other, _, _) = other_user(&pool, [44; 32]).await;
    let other_rotation = admitted(
        &api,
        fixture.rotation_uri(),
        &fresh_token(&api, other, Uuid::new_v4()),
        rotation,
    )
    .await;
    let free_while_held = api.state.request_byte_semaphore.available_permits();
    held_rotation.abort();
    other_rotation.abort();
    let _ = held_rotation.await;
    let _ = other_rotation.await;
    let free_after = api.state.request_byte_semaphore.available_permits();
    sqlx::query("DELETE FROM users WHERE id=$1")
        .bind(other)
        .execute(&pool)
        .await
        .unwrap();
    fixture.remove(&pool).await;

    assert_busy(&blob, "a blob over the account's byte share");
    assert_eq!(
        rmp_serde::from_slice::<ErrorResponse>(&blob.2).unwrap().message,
        "this account's share of the request body budget is in use"
    );
    assert_eq!(append.0, StatusCode::OK, "{}", error_code(&append.2));
    assert_eq!(free_while_held, all_permits - 2 * (rotation / (64 * 1024)));
    assert_eq!(free_after, all_permits);
}

// --- Body read deadlines ----------------------------------------------------

/// A body of at most 256 KiB has the small routes' whole-body deadline, on a
/// large route too: a trickle cannot hold a large slot for 90 s.
#[tokio::test]
async fn a_small_declared_body_gets_the_small_deadline() {
    let pool = test_pool().await;
    let api = unchecked_api(timeouts(1, 1, 30)).await;
    let fixture = Fixture::new(&pool).await;
    let body = append_body(&fixture.operation());
    let length = body.len();
    assert!(length <= 256 * 1024);
    let started = Instant::now();
    // About 2 s in all, a part every 200 ms: never idle for 1 s.
    let (status, _, response) = answer(send(
        &api,
        "/operations".to_string(),
        &fresh_token(&api, fixture.owner, Uuid::new_v4()),
        length,
        trickled(body, 10, Duration::from_millis(200)),
    ))
    .await;
    let elapsed = started.elapsed();
    let operations = operation_count(&pool, fixture.space()).await;
    fixture.remove(&pool).await;

    assert_eq!(
        (status.as_u16(), error_code(&response).as_str()),
        (408, "request_timeout"),
        "after {elapsed:?}"
    );
    assert_eq!(operations, 1);
}

fn timeouts(idle: u64, small_total: u64, max_total: u64) -> impl FnOnce(&mut crate::platform::config::Config) {
    move |config| {
        config.body_timeouts = BodyTimeouts {
            idle: Duration::from_secs(idle),
            small_total: Duration::from_secs(small_total),
            max_total: Duration::from_secs(max_total),
        };
    }
}

#[tokio::test]
async fn a_stalled_body_is_cut_after_the_idle_timeout() {
    let pool = test_pool().await;
    let api = unchecked_api(timeouts(1, 60, 60)).await;
    let fixture = Fixture::new(&pool).await;
    let body = append_body(&fixture.operation());
    let length = body.len();
    let (body, _gate) = stalled(body);
    let started = Instant::now();
    let (status, _, response) = answer(send(
        &api,
        "/operations".to_string(),
        &fresh_token(&api, fixture.owner, Uuid::new_v4()),
        length,
        body,
    ))
    .await;
    let elapsed = started.elapsed();
    let operations = operation_count(&pool, fixture.space()).await;
    fixture.remove(&pool).await;

    assert_eq!(
        (status.as_u16(), error_code(&response).as_str()),
        (408, "request_timeout")
    );
    // Well before the 60 s total deadline: the pause cut it.
    assert!(elapsed < Duration::from_secs(15), "{elapsed:?}");
    assert_eq!(operations, 1);
}

#[tokio::test]
async fn a_trickling_body_is_cut_at_the_total_deadline() {
    let pool = test_pool().await;
    let api = unchecked_api(timeouts(1, 3, 3)).await;
    let fixture = Fixture::new(&pool).await;
    let started = Instant::now();
    // A byte every 200 ms never trips the 1 s idle timeout.
    let (status, _, response) = answer(send(
        &api,
        "/operations".to_string(),
        &fresh_token(&api, fixture.owner, Uuid::new_v4()),
        1024 * 1024,
        endless_trickle(Duration::from_millis(200)),
    ))
    .await;
    let elapsed = started.elapsed();
    fixture.remove(&pool).await;

    assert_eq!(
        (status.as_u16(), error_code(&response).as_str()),
        (408, "request_timeout")
    );
    assert!(
        elapsed >= Duration::from_millis(2500),
        "the body must be read until the 3 s deadline, not cut early: {elapsed:?}"
    );
}

#[tokio::test]
async fn a_large_body_gets_a_deadline_by_its_size() {
    let defaults = test_config().body_timeouts;
    assert_eq!(defaults.large_body_deadline(0), Duration::from_secs(90));
    assert_eq!(defaults.large_body_deadline(125_000), Duration::from_secs(91));
    // 25 MiB at 1 Mbit/s.
    assert_eq!(
        defaults.large_body_deadline(26_214_400),
        Duration::from_micros(299_715_200)
    );
    assert_eq!(
        defaults.large_body_deadline(71_250_000),
        Duration::from_secs(660)
    );
    assert_eq!(
        defaults.large_body_deadline(71_375_000),
        Duration::from_secs(660)
    );
    assert_eq!(
        defaults.large_body_deadline(u64::MAX),
        Duration::from_secs(660)
    );

    // A body that takes about 2 s is cut on a small route with a 1 s total,
    // and accepted on a large one when it is larger than 256 KiB.
    let pool = test_pool().await;
    let api = unchecked_api(timeouts(1, 1, 30)).await;
    let fixture = Fixture::new(&pool).await;
    let token = fresh_token(&api, fixture.owner, Uuid::new_v4());
    let small = vec![0x80_u8; 64];
    let small = answer(send(
        &api,
        "/spaces".to_string(),
        &token,
        small.len(),
        trickled(small, 10, Duration::from_millis(200)),
    ))
    .await;
    let (_, body) = blob_body();
    assert!(body.len() as u64 > crate::platform::config::SMALL_BODY_THRESHOLD);
    let large = answer(send(
        &api,
        format!("/spaces/{}/blobs", fixture.space()),
        &token,
        body.len(),
        trickled(body, 10, Duration::from_millis(200)),
    ))
    .await;
    let blobs = blob_count(&pool, fixture.space()).await;
    fixture.remove(&pool).await;

    assert_eq!(
        (small.0.as_u16(), error_code(&small.2).as_str()),
        (408, "request_timeout")
    );
    assert_eq!(large.0, StatusCode::OK, "{}", error_code(&large.2));
    assert_eq!(blobs, 1);
}
