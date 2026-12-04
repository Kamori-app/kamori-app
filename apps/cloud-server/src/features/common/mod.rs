//! Shared API transport helpers used across features.

mod authz;
mod errors;
mod msgpack;

pub use authz::{
    Principal, authorize_enrollment_principal, authorize_principal, authorize_session,
};
pub use errors::{
    ApiError, ErrorResponse, bad_request, conflict, internal_error, not_found, quota_exceeded,
    unauthenticated, unauthorized,
};
pub(crate) use errors::{SpaceRefusal, operation_id_conflict, read_refusal_error, refusal_error};
pub use msgpack::MsgPack;
