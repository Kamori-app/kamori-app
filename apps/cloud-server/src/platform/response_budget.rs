//! The process's budget for the bodies of the reads that can be large:
//! `GET /operations` (a page of up to 8 MiB, or one rotation snapshot of up
//! to 25 MiB), `GET /spaces` and `GET /spaces/trash` (metadata and the key
//! packages of every epoch).
//!
//! A read takes a place of its session (`KAMORI_MAX_READS_PER_SESSION`)
//! before its query. Once the size of its rows is known, and before their
//! payloads are fetched, it takes exactly that many bytes of its account's
//! share and of the process's budget, in 64 KiB permits, or is refused with
//! 503 `server_busy`. Its body is encoded once and sent in 64 KiB frames from
//! a task through a channel of one frame; the task holds the permits and
//! gives them back when the last frame is taken, when the client goes away,
//! or at a deadline: no frame taken for the idle timeout, or the whole body
//! not taken within 90 s plus its size at 40 000 B/s, at most
//! `KAMORI_MAX_BODY_TIMEOUT_SECONDS` (`BodyTimeouts::response_deadline`). A
//! cut body ends with an error, never as a short page.
//!
//! An empty page or list takes nothing of the budget. An account that holds
//! no other response bytes may take one response above its share, up to the
//! process's whole budget; a response above that budget is refused.

use std::io;

use axum::{
    body::{Body, Bytes},
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::Serialize;
use tokio::sync::{OwnedSemaphorePermit, mpsc};

use crate::{
    features::common::{
        ApiError, Principal, encode_msgpack, internal_error, server_busy, with_retry_after,
    },
    platform::{
        inflight::{ShareHold, ShareRefusal},
        state::AppState,
    },
};

const PERMIT_BYTES: u64 = 64 * 1024;
const FRAME_BYTES: usize = 64 * 1024;

/// The encoding of an empty page or list is at most this, and is sent
/// without taking anything of the budget: an empty poll costs nothing.
const EMPTY_BODY_BYTES: u64 = 1024;

/// The largest body a hold of `estimate` bytes sends without topping up: an
/// estimate of zero, an empty page or list, covers `EMPTY_BODY_BYTES`.
pub(crate) fn body_bound(estimate: u64) -> u64 {
    if estimate == 0 {
        EMPTY_BODY_BYTES
    } else {
        estimate
    }
}

fn permits_for(bytes: u64) -> u64 {
    bytes.div_ceil(PERMIT_BYTES)
}

fn share_refusal(refusal: ShareRefusal) -> ApiError {
    server_busy(match refusal {
        ShareRefusal::Session | ShareRefusal::Account => {
            "this session has too many reads in flight"
        }
        ShareRefusal::AccountBytes => "this account's share of the response budget is in use",
    })
}

/// A read's place in its session, taken before its query.
pub struct ReadSlot {
    share: ShareHold,
}

/// Takes a place for a read of `principal`'s session.
pub(crate) fn take_read_slot(
    state: &AppState,
    principal: &Principal,
) -> Result<ReadSlot, ApiError> {
    state
        .read_shares
        .take(principal.session_id, principal.user_id, 0)
        .map(|share| ReadSlot { share })
        .map_err(share_refusal)
}

impl ReadSlot {
    /// Takes `bytes` of the account's share and of the process's budget for
    /// the read's response, without waiting. Zero bytes, an empty page or
    /// list, take nothing. An account that holds no other response may take
    /// one above its share, up to the whole process budget.
    pub(crate) fn reserve(self, state: &AppState, bytes: u64) -> Result<ResponseHold, ApiError> {
        let mut share = self.share;
        share
            .add_bytes_alone_may_exceed(bytes)
            .map_err(share_refusal)?;
        let permits = acquire(state, permits_for(bytes))?;
        Ok(ResponseHold {
            share,
            permits,
            bytes,
        })
    }
}

fn acquire(state: &AppState, permits: u64) -> Result<OwnedSemaphorePermit, ApiError> {
    u32::try_from(permits)
        .ok()
        .and_then(|permits| {
            state
                .response_byte_semaphore
                .clone()
                .try_acquire_many_owned(permits)
                .ok()
        })
        .ok_or_else(|| server_busy("response memory budget is exhausted"))
}

/// A response's bytes in its account's share and in the process's budget.
pub struct ResponseHold {
    share: ShareHold,
    permits: OwnedSemaphorePermit,
    bytes: u64,
}

impl ResponseHold {
    /// Grows the hold to `bytes` when the encoded body came out larger than
    /// its estimate; the estimates are upper bounds, so this is a guard.
    fn cover(&mut self, state: &AppState, bytes: u64) -> Result<(), ApiError> {
        if bytes <= body_bound(self.bytes) {
            return Ok(());
        }
        tracing::warn!(
            estimate = self.bytes,
            encoded = bytes,
            "a response is larger than its estimate"
        );
        self.share
            .add_bytes_alone_may_exceed(bytes - self.bytes)
            .map_err(share_refusal)?;
        let missing = permits_for(bytes) - permits_for(self.bytes);
        if missing > 0 {
            self.permits.merge(acquire(state, missing)?);
        }
        self.bytes = bytes;
        Ok(())
    }
}

/// Encodes `value` once and sends it in frames under `hold`; see the module.
pub(crate) fn framed_msgpack<T: Serialize>(
    state: &AppState,
    mut hold: ResponseHold,
    value: T,
) -> Response {
    let body = match encode_msgpack(&value) {
        Ok(body) => body,
        Err(error) => return internal_error(error).into_response(),
    };
    drop(value);
    if let Err(refusal) = hold.cover(state, body.len() as u64) {
        return with_retry_after(refusal);
    }
    let length = body.len();
    let timeouts = state.config.body_timeouts;
    let idle = timeouts.idle;
    let deadline = tokio::time::Instant::now() + timeouts.response_deadline(length as u64);
    let (frames, received) = mpsc::channel::<Bytes>(1);
    tokio::spawn(async move {
        let _hold = hold;
        for chunk in body.chunks(FRAME_BYTES) {
            // A copy: a slice would keep the whole body alive in the last
            // frames after the permits are given back.
            let frame = Bytes::copy_from_slice(chunk);
            let until = deadline.min(tokio::time::Instant::now() + idle);
            match tokio::time::timeout_at(until, frames.send(frame)).await {
                Ok(Ok(())) => {}
                // The client went away.
                Ok(Err(_)) => return,
                Err(_) => {
                    tracing::warn!(bytes = length, "a response was cut at its deadline");
                    return;
                }
            }
        }
    });
    let stream = futures_util::stream::unfold(
        (received, 0_usize, false),
        move |(mut received, sent, ended)| async move {
            if ended {
                return None;
            }
            match received.recv().await {
                Some(frame) => {
                    let sent = sent + frame.len();
                    Some((Ok(frame), (received, sent, false)))
                }
                None if sent < length => Some((
                    Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "the response was cut at its deadline",
                    )),
                    (received, sent, true),
                )),
                None => None,
            }
        },
    );
    (
        StatusCode::OK,
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/msgpack"),
            ),
            (header::CONTENT_LENGTH, HeaderValue::from(length)),
        ],
        Body::from_stream(stream),
    )
        .into_response()
}
