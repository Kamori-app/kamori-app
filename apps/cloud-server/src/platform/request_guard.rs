//! Admission control for authenticated endpoints with large request bodies,
//! and read deadlines for every request body.

use std::{
    collections::HashSet,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use axum::{
    body::Body,
    extract::{FromRequestParts, Request, State},
    http::{Method, StatusCode, header, request::Parts},
    middleware::Next,
    response::{IntoResponse, Response},
};
use tokio::sync::OwnedSemaphorePermit;
use tower_http::timeout::{DeadlineBody, TimeoutBody};
use uuid::Uuid;

use crate::{
    features::common::{
        AdmittedSession, ApiError, ErrorResponse, MsgPack, authorize_principal, payload_too_large,
        server_busy, unauthenticated, with_retry_after,
    },
    platform::{inflight::ShareRefusal, state::AppState},
};

const BYTE_PERMIT_SIZE: u64 = 64 * 1024;

fn is_large_protected_request(method: &Method, path: &str) -> bool {
    if method != Method::POST {
        return false;
    }
    path == "/operations"
        || (path.starts_with("/spaces/") && path.ends_with("/blobs"))
        || is_rotation(path)
}

/// Key rotations: `rotate-key` and the member revocation that rotates.
fn is_rotation(path: &str) -> bool {
    path.starts_with("/spaces/") && (path.ends_with("/rotate-key") || path.ends_with("/revoke"))
}

/// The body limit of a large route (`is_large_protected_request`), the same
/// constant its router passes to `DefaultBodyLimit`.
fn route_body_limit(path: &str) -> u64 {
    let limit = if is_rotation(path) {
        crate::features::spaces::router::ROTATION_BODY_LIMIT
    } else if path == "/operations" {
        crate::features::operations::router::APPEND_BODY_LIMIT
    } else {
        crate::features::cas::router::UPLOAD_BODY_LIMIT
    };
    limit as u64
}

/// The largest body any large route accepts.
pub(crate) fn largest_request_body() -> u64 {
    [
        crate::features::spaces::router::ROTATION_BODY_LIMIT,
        crate::features::operations::router::APPEND_BODY_LIMIT,
        crate::features::cas::router::UPLOAD_BODY_LIMIT,
    ]
    .into_iter()
    .max()
    .unwrap_or_default() as u64
}

/// A refusal for a budget in use: 503 `server_busy` with `Retry-After`.
fn busy(message: &'static str) -> Response {
    with_retry_after(server_busy(message))
}

impl ShareRefusal {
    fn large_request_message(self) -> &'static str {
        match self {
            ShareRefusal::Session => "this session has too many large requests in flight",
            ShareRefusal::Account => "this account has too many large requests in flight",
            ShareRefusal::AccountBytes => {
                "this account's share of the request body budget is in use"
            }
        }
    }
}

fn rejection(status: StatusCode, code: &'static str, message: &'static str) -> Response {
    (status, MsgPack(ErrorResponse::new(code, message))).into_response()
}

/// Bounds a request body: `idle` between two parts and `total` for all of it,
/// counted from now. Either answers 408 through `MsgPack`.
fn with_body_deadline(request: Request, idle: Duration, total: Duration) -> Request {
    request.map(|body| Body::new(DeadlineBody::new(total, TimeoutBody::new(idle, body))))
}

/// Marks a session as having a key rotation in flight until dropped.
struct SessionMark {
    sessions: Arc<Mutex<HashSet<Uuid>>>,
    session_id: Uuid,
}

impl SessionMark {
    fn take(sessions: &Arc<Mutex<HashSet<Uuid>>>, session_id: Uuid) -> Option<Self> {
        let inserted = sessions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(session_id);
        inserted.then(|| Self {
            sessions: sessions.clone(),
            session_id,
        })
    }
}

impl Drop for SessionMark {
    fn drop(&mut self) {
        self.sessions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.session_id);
    }
}

/// One of the process's rotation slots, held by a rotation from admission
/// until its last part ends: the request, or a blocking job of it that
/// outlives the request after a timeout or a dropped connection. The
/// session's mark goes with it.
struct RotationSlot {
    _permit: OwnedSemaphorePermit,
    _session: SessionMark,
}

/// A shared hold on a rotation slot; the slot is freed when the last clone
/// is dropped.
#[derive(Clone)]
pub struct RotationPermit {
    _slot: Arc<RotationSlot>,
}

impl<S: Send + Sync> FromRequestParts<S> for RotationPermit {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        parts
            .extensions
            .get::<RotationPermit>()
            .cloned()
            .ok_or_else(|| unauthenticated("request was not admitted"))
    }
}

/// Takes a rotation slot for `session_id`: one rotation per session, and at
/// most `KAMORI_MAX_CONCURRENT_ROTATIONS` per process.
fn take_rotation_slot(state: &AppState, session_id: Uuid) -> Result<RotationPermit, Response> {
    let Some(session) = SessionMark::take(&state.active_rotation_sessions, session_id) else {
        return Err(with_retry_after(server_busy(
            "a key rotation of this session is already in progress",
        )));
    };
    let Ok(permit) = state.rotation_semaphore.clone().try_acquire_owned() else {
        return Err(with_retry_after(server_busy(
            "key rotation concurrency limit reached",
        )));
    };
    Ok(RotationPermit {
        _slot: Arc::new(RotationSlot {
            _permit: permit,
            _session: session,
        }),
    })
}

pub async fn enforce(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let timeouts = state.config.body_timeouts;
    if !is_large_protected_request(request.method(), request.uri().path()) {
        let request = with_body_deadline(request, timeouts.idle, timeouts.small_total);
        return next.run(request).await;
    }
    // Admission: the access token and the session are checked once, before
    // the body. After the body, the handler re-checks the session in the
    // database but not the token's expiry (C53).
    let principal = match authorize_principal(&state, request.headers()).await {
        Ok(principal) => principal,
        Err(error) => return error.into_response(),
    };
    let Some(content_length) = request
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
    else {
        return rejection(
            StatusCode::LENGTH_REQUIRED,
            "length_required",
            "Content-Length is required for this endpoint",
        );
    };
    // A declared length above the route's own limit would be refused by the
    // body reader anyway; refusing it here keeps it from taking a rotation
    // slot, the byte budget and a long body deadline first.
    if content_length > route_body_limit(request.uri().path()) {
        return payload_too_large("request body exceeds this endpoint's limit").into_response();
    }
    if content_length > state.config.max_inflight_request_bytes {
        return rejection(
            StatusCode::PAYLOAD_TOO_LARGE,
            "payload_too_large",
            "request exceeds the process body budget",
        );
    }
    // One session's and one account's shares before the process's budgets,
    // so that no principal can take all of them.
    let _share = match state.large_request_shares.take(
        principal.session_id,
        principal.user_id,
        content_length,
    ) {
        Ok(share) => share,
        Err(refusal) => return busy(refusal.large_request_message()),
    };
    let rotation = if is_rotation(request.uri().path()) {
        match take_rotation_slot(&state, principal.session_id) {
            Ok(permit) => Some(permit),
            Err(refusal) => return refusal,
        }
    } else {
        None
    };
    let Ok(_request_permit) = state.large_request_semaphore.clone().try_acquire_owned() else {
        return busy("large request concurrency limit reached");
    };
    let permits = content_length.div_ceil(BYTE_PERMIT_SIZE).max(1);
    let Ok(permits) = u32::try_from(permits) else {
        return rejection(
            StatusCode::PAYLOAD_TOO_LARGE,
            "payload_too_large",
            "request is too large",
        );
    };
    let Ok(_byte_permits) = state
        .request_byte_semaphore
        .clone()
        .try_acquire_many_owned(permits)
    else {
        return busy("request body memory budget is exhausted");
    };
    let mut request = request;
    request
        .extensions_mut()
        .insert(AdmittedSession::from(&principal));
    // The guard holds the rotation's slot for the whole request, its
    // transaction included; the blocking jobs hold their own clones past it.
    let _rotation_hold = rotation.clone();
    if let Some(rotation) = rotation {
        request.extensions_mut().insert(rotation);
    }
    // The body's deadline counts from admission and follows the declared
    // length: a small body gets the small routes' deadline.
    let request = with_body_deadline(
        request,
        timeouts.idle,
        timeouts.request_deadline(content_length),
    );
    next.run(request).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_large_authenticated_writes_are_guarded() {
        assert!(is_large_protected_request(&Method::POST, "/operations"));
        assert!(is_large_protected_request(
            &Method::POST,
            "/spaces/00000000-0000-0000-0000-000000000001/blobs"
        ));
        assert!(is_large_protected_request(
            &Method::POST,
            "/spaces/00000000-0000-0000-0000-000000000001/rotate-key"
        ));
        assert!(is_large_protected_request(
            &Method::POST,
            "/spaces/00000000-0000-0000-0000-000000000001/members/00000000-0000-0000-0000-000000000002/revoke"
        ));
        assert!(!is_large_protected_request(&Method::GET, "/operations"));
        assert!(!is_large_protected_request(
            &Method::POST,
            "/auth/signin/start"
        ));
        assert!(!is_large_protected_request(
            &Method::POST,
            "/spaces/00000000-0000-0000-0000-000000000001/blobs/not-a-route"
        ));
    }
}
