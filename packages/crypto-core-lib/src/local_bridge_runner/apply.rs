//! Writes operations together with everything derived from them.
//!
//! The functions run inside the caller's transaction and never open their own.
//! SQLite failures stay reachable with `downcast_ref::<rusqlite::Error>()`, so a
//! caller can tell a storage failure from an operation it cannot apply.

use std::collections::{BTreeMap, HashMap};

use anyhow::{Context, Result, anyhow};
use rusqlite::{Connection, Transaction};
use uuid::Uuid;

use super::{
    LocalResource,
    cache::{
        CachedOperationState, advance_last_seq, delete_resource, load_last_seq,
        load_operation_state, load_resource_head, quarantine_operation, quarantined_operations,
        queue_operation, reconcile_pim_stream, remove_quarantined_operation, store_resource_head,
        upsert_authoritative, upsert_operation_state,
    },
    cloud::CloudOperationsPage,
    compute_etag, dav_kind, dav_resource_id, default_resource_id, operation_resource_id, outbox,
    sync_scope,
};
use crate::{
    operation_envelope::{EnvelopeKind, OperationEnvelopeV1},
    pim::{PimOperationV1, PimSnapshotV2, materialize_projection},
};

/// Quarantined operations with this reason may become applicable later.
const UNRESOLVED_PIM_GRAPH: &str = "unresolved_pim_graph";

pub(crate) struct PageOutcome {
    pub(crate) applied: u64,
    pub(crate) cursor: u64,
    /// Why the page was not finished. Everything before that point is stored.
    pub(crate) stopped: Option<anyhow::Error>,
}

enum Payload {
    Operation(PimOperationV1),
    Snapshot(PimSnapshotV2),
}

/// Why an operation from the log was not applied.
enum Refusal {
    /// Only this operation is unusable. It is kept aside and the page goes on.
    Quarantine(&'static str, anyhow::Error),
    /// The operation may be fine, but this device cannot handle it yet. Skipping
    /// it would lose it, so the cursor must stay in front of it.
    Stop(anyhow::Error),
}

/// Applies a page of the cloud log, then retries quarantined operations that were
/// waiting for something. The caller's transaction commits the projection and the
/// cursor together, so an interrupted page is downloaded and applied again.
///
/// Returns an error only for a storage failure. The caller must then roll back:
/// moving on would quarantine good operations because of a full disk.
pub(crate) fn apply_page(
    tx: &mut Transaction<'_>,
    space_id: Uuid,
    keys: &BTreeMap<u32, [u8; 32]>,
    directory: &HashMap<Uuid, Vec<u8>>,
    page: &CloudOperationsPage,
) -> Result<PageOutcome> {
    let mut applied = 0_u64;
    let mut handled_through = None;
    let mut stopped = None;
    for stored in &page.operations {
        let (envelope, space_seq) = (&stored.envelope, stored.space_seq);
        let result = match open_envelope(envelope, space_seq, keys, directory) {
            Ok(Payload::Operation(operation)) => attempt(tx, |tx| {
                apply_operation(tx, space_id, space_seq, envelope, operation)
            })?
            .map_err(|error| Refusal::Quarantine(UNRESOLVED_PIM_GRAPH, error)),
            Ok(Payload::Snapshot(snapshot)) => attempt(tx, |tx| {
                apply_snapshot(tx, space_id, space_seq, envelope, snapshot)
            })?
            .map_err(Refusal::Stop),
            Err(refusal) => Err(refusal),
        };
        match result {
            Ok(()) => applied += 1,
            Err(Refusal::Quarantine(reason_code, error)) => {
                tracing::warn!(
                    %space_id,
                    client_op_id = %envelope.client_op_id,
                    space_seq,
                    reason_code,
                    %error,
                    "quarantined an authenticated operation that cannot be applied"
                );
                quarantine_operation(tx, envelope, space_seq, reason_code)?;
            }
            Err(Refusal::Stop(error)) => {
                stopped = Some(error);
                break;
            }
        }
        handled_through = Some(space_seq);
    }
    if stopped.is_none() && !page.operations.is_empty() {
        handled_through = Some(page.next_cursor);
    }
    let scope = sync_scope(space_id);
    if let Some(space_seq) = handled_through {
        advance_last_seq(tx, &scope, space_seq)?;
    }
    applied += retry_unresolved(tx, space_id, keys, directory)?;
    Ok(PageOutcome {
        applied,
        // Another sync of the same space may already be further ahead.
        cursor: load_last_seq(tx, &scope)?,
        stopped,
    })
}

/// Runs `f` so that it either completes or leaves nothing behind in `tx`. The
/// outer error is a storage failure, the inner one says why `f` cannot be applied.
fn attempt(
    tx: &mut Transaction<'_>,
    f: impl FnOnce(&Connection) -> Result<()>,
) -> Result<Result<()>> {
    let savepoint = tx.savepoint()?;
    match f(&savepoint) {
        Ok(()) => {
            savepoint.commit()?;
            Ok(Ok(()))
        }
        Err(error) if is_storage_failure(&error) => Err(error),
        Err(error) => {
            // Rolls back and releases, and unlike a drop reports a failure.
            savepoint.finish()?;
            Ok(Err(error))
        }
    }
}

/// `rusqlite` also reports a row it cannot convert. That concerns one operation,
/// while a failure of SQLite itself would hit every following one as well.
fn is_storage_failure(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        matches!(
            cause.downcast_ref(),
            Some(rusqlite::Error::SqliteFailure(..))
        )
    })
}

/// Verifies, decrypts and decodes an envelope.
fn open_envelope(
    envelope: &OperationEnvelopeV1,
    space_seq: u64,
    keys: &BTreeMap<u32, [u8; 32]>,
    directory: &HashMap<Uuid, Vec<u8>>,
) -> Result<Payload, Refusal> {
    let public_key = directory
        .get(&envelope.author_device_id)
        .ok_or_else(|| Refusal::Stop(anyhow!("operation author key is missing")))?;
    envelope
        .verify(public_key)
        .context("verify operation author signature")
        .map_err(Refusal::Stop)?;
    let key = keys.get(&envelope.key_epoch).ok_or_else(|| {
        Refusal::Stop(anyhow!(
            "missing security-space key epoch {} before cursor {space_seq}",
            envelope.key_epoch
        ))
    })?;
    let plaintext = envelope
        .open(key)
        .map_err(|error| Refusal::Quarantine("invalid_ciphertext", error))?;
    match envelope.envelope_kind {
        EnvelopeKind::Operation => {
            let operation = PimOperationV1::decode(&plaintext)
                .map_err(|error| Refusal::Quarantine("invalid_operation", error))?;
            if operation_resource_id(&operation) != envelope.stream_id {
                return Err(Refusal::Quarantine(
                    "operation_stream_mismatch",
                    anyhow!("operation stream mismatch"),
                ));
            }
            Ok(Payload::Operation(operation))
        }
        EnvelopeKind::Snapshot => {
            let snapshot = PimSnapshotV2::decode(&plaintext)
                .map_err(|error| Refusal::Quarantine("invalid_snapshot", error))?;
            if snapshot.resource_id != envelope.stream_id
                || snapshot.covers_through_space_seq > space_seq
            {
                return Err(Refusal::Quarantine(
                    "invalid_snapshot_context",
                    anyhow!("snapshot does not match its envelope"),
                ));
            }
            Ok(Payload::Snapshot(snapshot))
        }
        EnvelopeKind::Control => Err(Refusal::Stop(anyhow!(
            "unsupported mandatory key-control envelope version"
        ))),
    }
}

/// Applies quarantined operations whose missing parent has arrived since. One of
/// them may be the parent of another, so it goes on while any of them succeeds.
fn retry_unresolved(
    tx: &mut Transaction<'_>,
    space_id: Uuid,
    keys: &BTreeMap<u32, [u8; 32]>,
    directory: &HashMap<Uuid, Vec<u8>>,
) -> Result<u64> {
    let mut waiting = Vec::new();
    for (envelope, space_seq) in quarantined_operations(tx, space_id, UNRESOLVED_PIM_GRAPH)? {
        if let Ok(Payload::Operation(operation)) =
            open_envelope(&envelope, space_seq, keys, directory)
        {
            waiting.push((envelope, space_seq, operation));
        }
    }
    let mut applied = 0_u64;
    loop {
        let mut still_waiting = Vec::new();
        let mut made_progress = false;
        for (envelope, space_seq, operation) in waiting {
            let result = attempt(tx, |tx| {
                apply_operation(tx, space_id, space_seq, &envelope, operation.clone())?;
                remove_quarantined_operation(tx, space_id, envelope.client_op_id)
            })?;
            if result.is_ok() {
                applied += 1;
                made_progress = true;
            } else {
                still_waiting.push((envelope, space_seq, operation));
            }
        }
        if !made_progress {
            return Ok(applied);
        }
        waiting = still_waiting;
    }
}

/// Queues a local operation and makes it visible. Outside one transaction a crash
/// could leave an edit that is sent to other devices but missing on this one.
pub(super) fn commit_local_operation(
    tx: &Connection,
    envelope: &OperationEnvelopeV1,
    state: &CachedOperationState,
    created_at_ms: i64,
) -> Result<()> {
    queue_operation(tx, envelope, created_at_ms)?;
    if let Some(parent) = state.parent_operation_id {
        outbox::inherit_hold(tx, envelope.space_id, envelope.client_op_id, parent)?;
    }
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
        outbox::confirm(tx, space_id, known.client_op_id, space_seq)?;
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

/// Applies a stream's checkpoint. A branch that is already known, or whose local
/// head is newer than the checkpoint, stays as it is.
pub(super) fn apply_snapshot(
    tx: &Connection,
    space_id: Uuid,
    space_seq: u64,
    envelope: &OperationEnvelopeV1,
    snapshot: PimSnapshotV2,
) -> Result<()> {
    anyhow::ensure!(
        snapshot.resource_id == envelope.stream_id,
        "snapshot stream mismatch"
    );
    anyhow::ensure!(
        snapshot.covers_through_space_seq <= space_seq,
        "snapshot coverage exceeds its transport position"
    );
    let collection_id = space_id.to_string();
    let kind = dav_kind(snapshot.resource_kind);
    let logical_resource_id = default_resource_id(snapshot.resource_kind, snapshot.resource_id);
    let stream_id = envelope.stream_id;
    for branch in snapshot.branches {
        if load_operation_state(tx, &collection_id, branch.head_operation_id)?.is_some() {
            outbox::confirm(
                tx,
                space_id,
                branch.head_operation_id,
                snapshot.covers_through_space_seq,
            )?;
            continue;
        }
        if let Some(head_id) =
            load_resource_head(tx, &collection_id, &branch.projection_resource_id)?
            && let Some(head) = load_operation_state(tx, &collection_id, head_id)?
            && (head.space_seq == 0 || head.space_seq > snapshot.covers_through_space_seq)
        {
            tracing::debug!(
                %space_id,
                %stream_id,
                projection_resource_id = %branch.projection_resource_id,
                snapshot_coverage = snapshot.covers_through_space_seq,
                current_head_seq = head.space_seq,
                "ignored snapshot branch older than the current materialized head"
            );
            continue;
        }
        let payload = if branch.deleted {
            delete_resource(tx, kind, &collection_id, &branch.projection_resource_id)?;
            None
        } else {
            let projection = String::from_utf8(branch.materialized_projection)
                .context("snapshot projection is not UTF-8")?;
            upsert_authoritative(
                tx,
                &LocalResource {
                    kind,
                    collection_id: collection_id.clone(),
                    resource_id: branch.projection_resource_id.clone(),
                    etag: compute_etag(projection.as_bytes()),
                    payload: projection.clone(),
                    updated_at_ms: i64::try_from(space_seq).unwrap_or(i64::MAX),
                },
            )?;
            Some(projection)
        };
        let projection_resource_id = branch.projection_resource_id;
        upsert_operation_state(
            tx,
            &CachedOperationState {
                client_op_id: branch.head_operation_id,
                space_seq: snapshot.covers_through_space_seq,
                collection_id: collection_id.clone(),
                stream_id,
                logical_resource_id: logical_resource_id.clone(),
                materialized_resource_id: projection_resource_id.clone(),
                kind,
                payload,
                deleted: branch.deleted,
                parent_operation_id: None,
                seed_projection_resource_id: Some(projection_resource_id.clone()),
            },
        )?;
        store_resource_head(
            tx,
            &collection_id,
            &projection_resource_id,
            branch.head_operation_id,
        )?;
    }
    reconcile_pim_stream(tx, &collection_id, stream_id, &logical_resource_id, kind)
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
