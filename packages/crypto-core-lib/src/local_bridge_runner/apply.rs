//! Writes one operation together with everything derived from it.
//!
//! The functions run inside the caller's transaction and never open their own.
//! SQLite failures stay reachable with `downcast_ref::<rusqlite::Error>()`, so a
//! caller can tell a storage failure from an operation it cannot apply.

use anyhow::Result;
use rusqlite::Connection;
use uuid::Uuid;

use super::{
    cache::{
        CachedOperationState, acknowledge_operation, load_operation_state, queue_operation,
        reconcile_pim_stream, upsert_operation_state,
    },
    dav_kind, dav_resource_id, default_resource_id, operation_resource_id,
};
use crate::{
    operation_envelope::OperationEnvelopeV1,
    pim::{PimOperationV1, materialize_projection},
};

/// Queues a local operation and makes it visible. Outside one transaction a crash
/// could leave an edit that is sent to other devices but missing on this one.
pub(super) fn commit_local_operation(
    tx: &Connection,
    envelope: &OperationEnvelopeV1,
    state: &CachedOperationState,
    created_at_ms: i64,
) -> Result<()> {
    queue_operation(tx, envelope, created_at_ms)?;
    store_and_reconcile(tx, state)
}

/// Applies an operation from the cloud log. Delivering it again is harmless and
/// rebuilds the stream's projection if that is missing.
pub(super) fn apply_operation(
    tx: &Connection,
    space_id: Uuid,
    space_seq: u64,
    envelope: &OperationEnvelopeV1,
    operation: PimOperationV1,
) -> Result<()> {
    anyhow::ensure!(
        operation_resource_id(&operation) == envelope.stream_id,
        "operation stream mismatch"
    );
    let collection_id = space_id.to_string();
    if let Some(known) = load_operation_state(tx, &collection_id, envelope.client_op_id)? {
        acknowledge_operation(tx, &collection_id, known.client_op_id, space_seq)?;
        return reconcile(tx, &known);
    }
    let (resource_kind, resource_id, dependencies) = match &operation {
        PimOperationV1::Upsert(value) => (
            value.resource_kind,
            dav_resource_id(value),
            value.dependencies.as_slice(),
        ),
        PimOperationV1::Delete(value) => (
            value.resource_kind,
            value
                .projection_resource_id
                .clone()
                .unwrap_or_else(|| default_resource_id(value.resource_kind, value.resource_id)),
            value.dependencies.as_slice(),
        ),
    };
    let mut dependency_states = Vec::new();
    for dependency in dependencies {
        dependency_states.extend(load_operation_state(tx, &collection_id, *dependency)?);
    }
    anyhow::ensure!(
        dependency_states.len() == dependencies.len(),
        "PIM operation dependency is missing"
    );
    let parent_operation_id = dependencies.first().copied();
    let base_state = dependency_states.first();
    let payload = match &operation {
        PimOperationV1::Upsert(upsert) => Some(materialize_projection(
            upsert,
            base_state.and_then(|state| state.payload.as_deref()),
        )?),
        PimOperationV1::Delete(_) => None,
    };
    let canonical_resource_id = base_state
        .map(|state| state.logical_resource_id.clone())
        .unwrap_or(resource_id);
    store_and_reconcile(
        tx,
        &CachedOperationState {
            client_op_id: envelope.client_op_id,
            space_seq,
            collection_id,
            stream_id: envelope.stream_id,
            logical_resource_id: canonical_resource_id.clone(),
            materialized_resource_id: canonical_resource_id,
            kind: dav_kind(resource_kind),
            deleted: payload.is_none(),
            payload,
            parent_operation_id,
            seed_projection_resource_id: None,
        },
    )
}

fn store_and_reconcile(tx: &Connection, state: &CachedOperationState) -> Result<()> {
    upsert_operation_state(tx, state)?;
    reconcile(tx, state)
}

fn reconcile(tx: &Connection, state: &CachedOperationState) -> Result<()> {
    reconcile_pim_stream(
        tx,
        &state.collection_id,
        state.stream_id,
        &state.logical_resource_id,
        state.kind,
    )
}
