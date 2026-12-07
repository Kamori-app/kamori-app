//! Operation-log routes.

use axum::{Router, extract::DefaultBodyLimit, routing::post};

use crate::platform::state::AppState;

use super::handlers;

/// Largest body of an append request; the request guard refuses a larger
/// declared `Content-Length` before reading it.
pub(crate) const APPEND_BODY_LIMIT: usize = 26 * 1024 * 1024;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/operations", post(handlers::append).get(handlers::list))
        .layer(DefaultBodyLimit::max(APPEND_BODY_LIMIT))
}
