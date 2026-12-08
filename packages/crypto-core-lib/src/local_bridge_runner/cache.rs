#[cfg(test)]
use super::UpsertOutcome;
use super::cloud::CloudStorageUsage;
use super::sqlite::{CacheInner, open_caches, open_connection, registry_path};
#[cfg(feature = "local-bridge")]
use super::types::DavChange;
use super::types::{CacheKey, CacheOpenError, ItemCount, SpaceFull, SpaceRecord, SpaceStorage};
use super::{DavResourceKind, HoldState, LocalResource, SpaceStatus, SyncStopReason, sync_scope};
use anyhow::{Context, Result};
use rusqlite::{
    Connection, OptionalExtension, Transaction, TransactionBehavior, config::DbConfig, params,
};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::operation_envelope::OperationEnvelopeV1;
use crate::pim::{PimBranchAssignmentV1, PimBranchNodeV1, assign_pim_branches};
use sha2::{Digest, Sha256};

const DEFAULT_SYNC_SCOPE: &str = "workspace:personal";

#[derive(Clone, Debug)]
pub(crate) struct CachedOperationState {
    pub(crate) client_op_id: Uuid,
    /// Server-assigned transport sequence. Zero denotes a local operation not yet acknowledged.
    pub(crate) space_seq: u64,
    pub(crate) collection_id: String,
    pub(crate) stream_id: Uuid,
    pub(crate) logical_resource_id: String,
    pub(crate) materialized_resource_id: String,
    pub(crate) kind: DavResourceKind,
    pub(crate) payload: Option<String>,
    pub(crate) deleted: bool,
    pub(crate) parent_operation_id: Option<Uuid>,
    pub(crate) seed_projection_resource_id: Option<String>,
}

/// The confirmed branches of one item.
pub(crate) struct ConfirmedItem {
    pub(crate) stream_id: Uuid,
    pub(crate) branches: Vec<CachedOperationState>,
    /// The newest version with contents, if every branch is deleted.
    pub(crate) last_content: Option<CachedOperationState>,
}

fn normalize_sync_scope(scope: &str) -> &str {
    let trimmed = scope.trim();
    if trimmed.is_empty() {
        DEFAULT_SYNC_SCOPE
    } else {
        trimmed
    }
}

/// The key of an account's web cache: HKDF-SHA256 of its master key, with the salt
/// of [`web_cache_salt`]. Both come from the master key, so nothing is stored.
pub fn web_cache_key(master_key: &[u8; 32]) -> CacheKey {
    let mut key = Zeroizing::new([0_u8; 32]);
    hkdf_expand(master_key, b"kamori-web-cache-v1", &mut *key);
    CacheKey::with_salt(*key, web_cache_salt(master_key))
}

/// The SQLCipher salt of an account's web cache. The browser's storage would give a
/// new file an all-zero one.
pub fn web_cache_salt(master_key: &[u8; 32]) -> [u8; 16] {
    let mut salt = [0_u8; 16];
    hkdf_expand(master_key, b"kamori-web-cache-salt-v1", &mut salt);
    salt
}

fn hkdf_expand(master_key: &[u8; 32], label: &[u8], output: &mut [u8]) {
    hkdf::Hkdf::<Sha256>::new(None, master_key)
        .expand(label, output)
        .expect("HKDF-SHA256 gives up to 8160 bytes");
}

/// Opens the database and applies the key, then proves the key by reading the
/// schema. Nothing is written before that read succeeds, and a leftover WAL is
/// not checkpointed when the connection closes, so a file that cannot be opened
/// stays byte-for-byte unchanged.
///
/// Only SQLite's "not a database" (wrong key or damaged first page) and "malformed"
/// (damage further on) answers mean unreadable; missing folders, I/O errors,
/// permissions or a busy file keep their own text. The returned error is not
/// wrapped in context: callers must not hide `CacheOpenError` behind it.
pub(super) fn open_keyed(path: &Path, key: Option<&CacheKey>) -> Result<Connection> {
    // The browser's cache keeps a rollback journal, and the first read replays a
    // leftover one whatever the key. Prove the key first without touching it.
    #[cfg(target_arch = "wasm32")]
    if let Some(key) = key {
        prove_key_without_writing(path, key)?;
    }
    let conn =
        open_connection(path).with_context(|| format!("open sqlite db at {}", path.display()))?;
    // Closing a connection checkpoints a leftover WAL into the main file and
    // deletes it, even when the key was wrong. Keep that off until the key is
    // proven, so a rejected open changes neither file.
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)
        .context("keep the wal untouched until the key is verified")?;
    conn.busy_timeout(busy_timeout())?;
    if let Some(key) = key {
        apply_key(&conn, key)?;
    }
    read_schema(&conn)?;
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, false)
        .context("restore checkpoint on close")?;
    Ok(conn)
}

/// Proves that `key` opens the file, with a connection that neither writes nor replays
/// a rollback journal. A file that does not exist yet proves nothing and stays absent.
#[cfg(any(test, target_arch = "wasm32"))]
pub(super) fn prove_key_without_writing(path: &Path, key: &CacheKey) -> Result<()> {
    let conn = match super::sqlite::open_immutable(path) {
        Ok(conn) => conn,
        Err(rusqlite::Error::SqliteFailure(failure, _))
            if failure.code == rusqlite::ErrorCode::CannotOpen =>
        {
            return Ok(());
        }
        Err(error) => {
            return Err(error).with_context(|| format!("open sqlite db at {}", path.display()));
        }
    };
    apply_key(&conn, key)?;
    read_schema(&conn)
}

/// The literal form `x'<hex>'` is a ready key: SQLCipher skips PBKDF2. With a salt,
/// the form `x'<key><salt>'` gives a new file that salt instead of SQLCipher's own.
/// Every buffer holding the key is zeroized, and the pragma is sized up front so
/// that no push reallocates and frees a copy of the key.
fn apply_key(conn: &Connection, key: &CacheKey) -> Result<()> {
    let mut encoded = Zeroizing::new([0_u8; 96]);
    hex::encode_to_slice(key.key(), &mut encoded[..64]).expect("64 hex digits fit 32 bytes");
    let length = match key.salt() {
        Some(salt) => {
            hex::encode_to_slice(salt, &mut encoded[64..]).expect("32 hex digits fit 16 bytes");
            96
        }
        None => 64,
    };
    let mut pragma = Zeroizing::new(String::with_capacity(128));
    pragma.push_str("PRAGMA key = \"x'");
    pragma.push_str(std::str::from_utf8(&encoded[..length]).expect("hex digits are ASCII"));
    pragma.push_str("'\";");
    conn.execute_batch(&pragma).context("apply sqlcipher key")?;
    let _ = conn.pragma_update(None, "cipher_memory_security", 1_i64);
    Ok(())
}

/// Reads the schema, which proves the key.
fn read_schema(conn: &Connection) -> Result<()> {
    match conn.query_row("SELECT count(*) FROM sqlite_master", [], |row| {
        row.get::<_, i64>(0)
    }) {
        Ok(_) => Ok(()),
        Err(rusqlite::Error::SqliteFailure(failure, _))
            if matches!(
                failure.code,
                rusqlite::ErrorCode::NotADatabase | rusqlite::ErrorCode::DatabaseCorrupt
            ) =>
        {
            Err(CacheOpenError::Unreadable.into())
        }
        Err(error) => Err(error).context("read sqlite schema"),
    }
}

/// Creates required local tables for contacts/calendars/notes and sync metadata.
fn init_schema(conn: &mut Connection) -> Result<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS contacts (
            collection_id TEXT NOT NULL,
            resource_id TEXT NOT NULL,
            vcard TEXT NOT NULL,
            etag TEXT NOT NULL,
            updated_at_ms INTEGER NOT NULL,
            PRIMARY KEY (collection_id, resource_id)
        );

        CREATE TABLE IF NOT EXISTS calendars (
            collection_id TEXT NOT NULL,
            resource_id TEXT NOT NULL,
            ical TEXT NOT NULL,
            etag TEXT NOT NULL,
            updated_at_ms INTEGER NOT NULL,
            PRIMARY KEY (collection_id, resource_id)
        );

        CREATE TABLE IF NOT EXISTS notes (
            collection_id TEXT NOT NULL,
            resource_id TEXT NOT NULL,
            note_text TEXT NOT NULL,
            etag TEXT NOT NULL,
            updated_at_ms INTEGER NOT NULL,
            PRIMARY KEY (collection_id, resource_id)
        );

        CREATE TABLE IF NOT EXISTS sync_state (
            id INTEGER PRIMARY KEY CHECK (id = 1),
            last_seq_id INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS sync_cursors (
            scope TEXT PRIMARY KEY,
            last_seq_id INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS resource_heads (
            collection_id TEXT NOT NULL,
            resource_id TEXT NOT NULL,
            client_op_id TEXT NOT NULL,
            PRIMARY KEY (collection_id, resource_id)
        );

        CREATE TABLE IF NOT EXISTS operation_states (
            collection_id TEXT NOT NULL,
            client_op_id TEXT NOT NULL,
            stream_id TEXT NOT NULL,
            logical_resource_id TEXT NOT NULL,
            materialized_resource_id TEXT NOT NULL,
            resource_kind TEXT NOT NULL,
            payload TEXT,
            deleted INTEGER NOT NULL CHECK (deleted IN (0, 1)),
            space_seq INTEGER NOT NULL DEFAULT 0,
            parent_operation_id TEXT,
            seed_projection_resource_id TEXT,
            PRIMARY KEY (collection_id, client_op_id)
        );

        CREATE INDEX IF NOT EXISTS idx_operation_states_resource
            ON operation_states (collection_id, logical_resource_id);

        CREATE INDEX IF NOT EXISTS idx_operation_states_stream
            ON operation_states (collection_id, stream_id);

        CREATE TABLE IF NOT EXISTS operation_outbox (
            space_id TEXT NOT NULL,
            client_op_id TEXT NOT NULL,
            envelope BLOB NOT NULL,
            created_at_ms INTEGER NOT NULL,
            queue_order INTEGER NOT NULL,
            PRIMARY KEY (space_id, client_op_id)
        );

        CREATE UNIQUE INDEX IF NOT EXISTS idx_operation_outbox_queue_order
            ON operation_outbox (queue_order);

        -- An edit without a row here simply waits to be sent. `root_op_id` is the
        -- edit the server refused; the others depend on it.
        CREATE TABLE IF NOT EXISTS outbox_holds (
            space_id TEXT NOT NULL,
            client_op_id TEXT NOT NULL,
            root_op_id TEXT NOT NULL,
            state TEXT NOT NULL CHECK (state IN ('blocked', 'waiting_for_keys')),
            reason_code TEXT NOT NULL,
            tried_at_ms INTEGER NOT NULL,
            PRIMARY KEY (space_id, client_op_id),
            FOREIGN KEY (space_id, client_op_id)
                REFERENCES operation_outbox (space_id, client_op_id) ON DELETE CASCADE
        );

        -- The device that signed each queued edit, so that the edits of the signed-in
        -- device are found without decoding the queue. The cache is shared by every
        -- account of a phone.
        CREATE TABLE IF NOT EXISTS outbox_authors (
            space_id TEXT NOT NULL,
            client_op_id TEXT NOT NULL,
            author_device_id TEXT NOT NULL,
            PRIMARY KEY (space_id, client_op_id),
            FOREIGN KEY (space_id, client_op_id)
                REFERENCES operation_outbox (space_id, client_op_id) ON DELETE CASCADE
        );

        -- The newest snapshot applied to each item. Everything the server had
        -- accepted up to this position is part of it.
        CREATE TABLE IF NOT EXISTS stream_checkpoints (
            collection_id TEXT NOT NULL,
            stream_id TEXT NOT NULL,
            covers_through_seq INTEGER NOT NULL,
            PRIMARY KEY (collection_id, stream_id)
        );

        -- The highest position that a space's cursor was raised to over a part of
        -- the log this device never pulled.
        CREATE TABLE IF NOT EXISTS skipped_log (
            space_id TEXT PRIMARY KEY,
            through_seq INTEGER NOT NULL
        );

        -- `synced_epoch` is the newest key that the whole log was received with.
        -- `stopped_reason` is empty if the last cycle got to the end.
        CREATE TABLE IF NOT EXISTS space_sync_status (
            space_id TEXT PRIMARY KEY,
            synced_epoch INTEGER,
            synced_at_ms INTEGER,
            stopped_reason TEXT
        );

        -- What a discard of a stuck edit answered, under the id the client gave it,
        -- so that a repeat answers alike. Apart from the queue and the versions,
        -- which the discard removes.
        CREATE TABLE IF NOT EXISTS discarded_edits (
            space_id TEXT NOT NULL,
            client_op_id TEXT NOT NULL,
            operation_id TEXT NOT NULL,
            discarded INTEGER NOT NULL,
            PRIMARY KEY (space_id, client_op_id)
        );

        CREATE TABLE IF NOT EXISTS quarantined_operations (
            space_id TEXT NOT NULL,
            client_op_id TEXT NOT NULL,
            space_seq INTEGER NOT NULL,
            reason_code TEXT NOT NULL,
            envelope BLOB NOT NULL,
            quarantined_at_ms INTEGER NOT NULL,
            PRIMARY KEY (space_id, client_op_id)
        );

        CREATE TABLE IF NOT EXISTS dav_changes (
            revision INTEGER PRIMARY KEY AUTOINCREMENT,
            resource_kind TEXT NOT NULL,
            collection_id TEXT NOT NULL,
            resource_id TEXT NOT NULL,
            etag TEXT,
            deleted INTEGER NOT NULL CHECK (deleted IN (0, 1))
        );

        CREATE INDEX IF NOT EXISTS idx_dav_changes_collection_revision
            ON dav_changes (resource_kind, collection_id, revision);

        CREATE TABLE IF NOT EXISTS runtime_credentials (
            id INTEGER PRIMARY KEY CHECK (id = 1),
            access_token TEXT NOT NULL,
            refresh_token TEXT NOT NULL,
            previous_refresh_hash BLOB NOT NULL
        );

        CREATE TABLE IF NOT EXISTS refresh_credential_scope (
            id INTEGER PRIMARY KEY CHECK (id = 1),
            endpoint TEXT NOT NULL,
            account TEXT
        );

        -- The spaces an account remembers, with their keys. The cache is shared by
        -- every account that signed in on the device, so each row names the server
        -- and the account it belongs to. The key is protected by the cache encryption.
        CREATE TABLE IF NOT EXISTS remembered_spaces (
            server TEXT NOT NULL,
            account TEXT NOT NULL,
            space_id TEXT NOT NULL,
            name TEXT NOT NULL,
            key_epoch INTEGER NOT NULL,
            cmk BLOB NOT NULL,
            sync_start_seq INTEGER NOT NULL,
            read_only INTEGER NOT NULL CHECK (read_only IN (0, 1)),
            PRIMARY KEY (server, account, space_id)
        );

        CREATE TABLE IF NOT EXISTS account_settings (
            server TEXT NOT NULL,
            account TEXT NOT NULL,
            dav_enabled INTEGER NOT NULL CHECK (dav_enabled IN (0, 1)),
            PRIMARY KEY (server, account)
        );

        -- What the server last said about the log of each space: its usage, its soft
        -- limit and the state of its owner's account. New and changed items are
        -- refused at the soft limit.
        CREATE TABLE IF NOT EXISTS space_storage (
            space_id TEXT PRIMARY KEY,
            space_used INTEGER NOT NULL,
            space_soft INTEGER NOT NULL,
            account_state TEXT NOT NULL,
            updated_at_ms INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS refresh_rotation_attempt (
            id INTEGER PRIMARY KEY CHECK (id = 1),
            refresh_token_hash BLOB NOT NULL,
            rotation_request_id TEXT NOT NULL
        );

        INSERT OR IGNORE INTO sync_state (id, last_seq_id) VALUES (1, 0);
        INSERT INTO sync_cursors (scope, last_seq_id)
        SELECT 'workspace:personal', last_seq_id
        FROM sync_state
        WHERE id = 1
        ON CONFLICT(scope) DO NOTHING;
        "#,
    )?;
    tx.commit()?;
    Ok(())
}

/// The suffix under which [`reset_unreadable_cache`] set the cache files aside. The
/// caller keeps the cache key, if there was one, under the same suffix.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetAside {
    /// `.unreadable-<unix ms>`, appended to the name of every file that was moved.
    pub suffix: String,
}

/// Sets aside a cache file that cannot be opened, so that the next open creates a
/// new one. Nothing is deleted: the main file, `-wal` and `-shm` are renamed with
/// [`SetAside::suffix`], and the main file goes last.
///
/// With a key, the file is set aside only if that key does not open it, and the
/// open is repeated a second time. Without a key (the key was lost), only a file
/// that is not open in this process is set aside. The file may hold edits that were
/// never sent: call this only after the user confirmed it, and pass `None` only
/// after the key store answered that there is no key. Every answer other than
/// [`CacheOpenError::Unreadable`], and any failure to read the files from disk, is
/// an error and moves nothing. A cache without any file is a success that moves
/// nothing.
///
/// A `-wal` or `-shm` left without its main file is still a cache (both apps count
/// it as one) and is set aside as well, with or without a key: there is no database
/// file the key could open, and a `-wal` is never read on its own; an open would
/// only create a new, empty main file next to it.
pub fn reset_unreadable_cache(path: &Path, key: Option<CacheKey>) -> Result<SetAside> {
    // Held to the end: nobody in this process can open the file between the checks
    // and the renames.
    let caches = open_caches();
    let suffix = format!(".unreadable-{}", super::rt::now_unix_ms());
    let exists = |extra: &str| {
        let mut file = path.as_os_str().to_owned();
        file.push(extra);
        let file = PathBuf::from(file);
        file.try_exists()
            .with_context(|| format!("look for the local cache at {}", file.display()))
    };
    let has_main = exists("")?;
    // Opening a missing file would create it.
    if !has_main && !exists("-wal")? && !exists("-shm")? {
        return Ok(SetAside { suffix });
    }
    let path = registry_path(path)?;
    anyhow::ensure!(
        caches
            .get(&path)
            .is_none_or(|inner| inner.strong_count() == 0),
        "the local cache is in use and was not set aside"
    );
    let named = |extra: &str, ending: &str| {
        let mut file = path.clone().into_os_string();
        file.push(extra);
        file.push(ending);
        PathBuf::from(file)
    };
    // A disk that cannot be read must not look like a damaged file: the data may
    // be fine, and the answer "unreadable" would invite the user to set it aside.
    let read_everything = || -> Result<()> {
        for extra in ["", "-wal"] {
            match std::fs::read(named(extra, "")) {
                Err(error)
                    if (extra == "-wal" || !has_main)
                        && error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(error)
                        .with_context(|| format!("read {}", named(extra, "").display()));
                }
                Ok(_) => {}
            }
        }
        Ok(())
    };
    read_everything()?;
    if let Some(key) = key.filter(|_| has_main) {
        // The same steps as a normal open: some damage is met only by the schema
        // setup. Twice, because one failed read must not decide.
        for _ in 0..2 {
            match open_cache(&path, Some(&key)) {
                Ok(_) => anyhow::bail!("the local cache can be opened and was not set aside"),
                Err(error) if matches!(error.downcast_ref(), Some(CacheOpenError::Unreadable)) => {}
                Err(error) => return Err(error),
            }
            read_everything()?;
        }
    }
    // The main file goes last. A crash before that leaves the old unreadable file,
    // and the reset can be repeated. The other way round, the next start would
    // create a new main file next to the old `-wal`.
    for extra in ["-wal", "-shm", ""] {
        let (from, to) = (named(extra, ""), named(extra, &suffix));
        match std::fs::symlink_metadata(&from) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(error).with_context(|| format!("look for {}", from.display()));
            }
            Ok(_) => {}
        }
        anyhow::ensure!(
            !to.try_exists().unwrap_or(true),
            "{} already exists",
            to.display()
        );
        std::fs::rename(&from, &to).with_context(|| format!("set {} aside", from.display()))?;
    }
    Ok(SetAside { suffix })
}

/// A stand-in for the disk: an error from it replaces the open.
#[cfg(test)]
type OpenHook = Box<dyn FnMut(usize) -> Option<anyhow::Error>>;

#[cfg(test)]
thread_local! {
    /// Called at the start of every [`open_cache`] with the number of earlier calls;
    /// an error stands in for a failing disk.
    static TEST_OPEN_HOOK: std::cell::RefCell<Option<OpenHook>> =
        const { std::cell::RefCell::new(None) };
    static TEST_OPEN_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Opens a cache file for use: key, durability settings and schema.
///
/// The setup reads pages that the proof of the key did not need. Damage found there
/// makes the file just as unreadable, and the schema transaction is rolled back.
fn open_cache(path: &Path, key: Option<&CacheKey>) -> Result<Connection> {
    #[cfg(test)]
    {
        let call = TEST_OPEN_CALLS.get();
        TEST_OPEN_CALLS.set(call + 1);
        let fault =
            TEST_OPEN_HOOK.with_borrow_mut(|hook| hook.as_mut().and_then(|hook| hook(call)));
        if let Some(error) = fault {
            return Err(error);
        }
    }
    let mut conn = open_keyed(path, key)?;
    prepare_connection(&mut conn).map_err(|error| {
        match error
            .downcast_ref()
            .and_then(rusqlite::Error::sqlite_error_code)
        {
            Some(rusqlite::ErrorCode::DatabaseCorrupt) => CacheOpenError::Unreadable.into(),
            _ => error,
        }
    })?;
    Ok(conn)
}

/// Other processes are not covered by our mutex and may hold the file briefly.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

#[cfg(test)]
thread_local! {
    static TEST_BUSY_TIMEOUT: std::cell::Cell<Duration> = const { std::cell::Cell::new(BUSY_TIMEOUT) };
}

fn busy_timeout() -> Duration {
    #[cfg(test)]
    return TEST_BUSY_TIMEOUT.get();
    #[cfg(not(test))]
    BUSY_TIMEOUT
}

fn prepare_connection(conn: &mut Connection) -> Result<()> {
    // Apple systems flush the drive's own cache only with `fullfsync`.
    #[cfg(not(target_arch = "wasm32"))]
    const SETTINGS: &str = r#"
        PRAGMA journal_mode = WAL;
        PRAGMA synchronous = FULL;
        PRAGMA fullfsync = ON;
        PRAGMA foreign_keys = ON;
        "#;
    // The browser's storage has no shared memory for a WAL: a rollback journal,
    // which every commit flushes.
    #[cfg(target_arch = "wasm32")]
    const SETTINGS: &str = r#"
        PRAGMA journal_mode = DELETE;
        PRAGMA synchronous = FULL;
        PRAGMA foreign_keys = ON;
        "#;
    conn.execute_batch(SETTINGS)?;
    init_schema(conn)
}

/// Whether `key` does not open the cache, asked twice, as [`reset_unreadable_cache`]
/// does, so that one failed read does not decide. A cache that opens is `false`; any
/// other answer is an error. The cache must exist: opening creates a missing one.
#[cfg(target_arch = "wasm32")]
pub(crate) fn confirm_unreadable(path: &Path, key: &CacheKey) -> Result<bool> {
    let caches = open_caches();
    let path = registry_path(path)?;
    anyhow::ensure!(
        caches
            .get(&path)
            .is_none_or(|inner| inner.strong_count() == 0),
        "the local cache is in use and was not set aside"
    );
    for _ in 0..2 {
        match open_cache(&path, Some(key)) {
            Ok(_) => return Ok(false),
            Err(error) if matches!(error.downcast_ref(), Some(CacheOpenError::Unreadable)) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(true)
}

/// SQLite cache access layer for decrypted DAV resources.
///
/// Every handle to the same file in this process shares one connection, so its
/// owners (the runner, the credential store, background sync) take turns instead
/// of competing for SQLite's file lock.
#[derive(Clone)]
pub(crate) struct LocalCache {
    /// `None` only while the handle is being dropped.
    inner: Option<Arc<CacheInner>>,
}

impl Drop for LocalCache {
    /// The last owner closes the connection. Doing that under the registry lock
    /// makes a concurrent open wait for the close instead of meeting it halfway.
    fn drop(&mut self) {
        let mut caches = open_caches();
        drop(self.inner.take());
        caches.retain(|_, inner| inner.strong_count() > 0);
    }
}

impl LocalCache {
    /// Returns a handle to the file's shared connection, opening it if needed.
    ///
    /// The registry stays locked for the whole open, so two first opens cannot
    /// create two connections, and a failed open leaves nothing behind.
    pub(crate) fn new(path: PathBuf, key: Option<CacheKey>) -> Result<Self> {
        let path = registry_path(&path)?;
        let mut caches = open_caches();
        if let Some(inner) = caches.get(&path).and_then(|inner| inner.upgrade()) {
            if inner.key != key {
                return Err(CacheOpenError::Unreadable.into());
            }
            return Ok(Self { inner: Some(inner) });
        }
        let inner = Arc::new(CacheInner {
            conn: Mutex::new(open_cache(&path, key.as_ref())?),
            key,
        });
        caches.insert(path, Arc::downgrade(&inner));
        Ok(Self { inner: Some(inner) })
    }

    fn shared(&self) -> &Arc<CacheInner> {
        self.inner.as_ref().expect("cache handle is in use")
    }

    fn has_key(&self) -> bool {
        self.shared().key.is_some()
    }

    /// A panic in an earlier closure must not lock the cache for good. Unwinding
    /// already rolled its transaction back, so the connection is still usable.
    fn lock(&self) -> MutexGuard<'_, Connection> {
        self.shared()
            .conn
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Runs a read on the shared connection.
    ///
    /// The lock is not reentrant: `f` must not call any `LocalCache` method, not
    /// even on another handle. Share helpers that take `&Connection` instead.
    pub(crate) fn read<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        f(&self.lock())
    }

    /// Runs `f` in one `IMMEDIATE` transaction and commits it only on `Ok`.
    ///
    /// `IMMEDIATE` takes the write lock up front: a transaction that starts with a
    /// read and upgrades later can fail without waiting for `busy_timeout`. The
    /// same rule about `LocalCache` methods applies as in [`Self::read`].
    pub(crate) fn write<T>(&self, f: impl FnOnce(&mut Transaction<'_>) -> Result<T>) -> Result<T> {
        let mut conn = self.lock();
        let mut tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let value = f(&mut tx)?;
        tx.commit()?;
        Ok(value)
    }

    /// A newly authenticated session deliberately replaces only credential
    /// state. One transaction keeps an old OS anchor from seeing an empty gap.
    pub(crate) fn start_refresh_session(
        &self,
        endpoint: &str,
        account: &str,
        access: &str,
        refresh: &str,
    ) -> Result<()> {
        anyhow::ensure!(
            self.has_key(),
            "encrypted cache is required for token rotation"
        );
        self.write(|tx| {
            tx.execute("DELETE FROM refresh_rotation_attempt", [])?;
            // The new session is the answer to this stop. Other reasons are still true.
            tx.execute("UPDATE space_sync_status SET stopped_reason = NULL WHERE stopped_reason = 'session_ended'", [])?;
            tx.execute("INSERT INTO runtime_credentials (id, access_token, refresh_token, previous_refresh_hash) VALUES (1, ?1, ?2, ?3) ON CONFLICT(id) DO UPDATE SET access_token = excluded.access_token, refresh_token = excluded.refresh_token, previous_refresh_hash = excluded.previous_refresh_hash", params![access, refresh, Sha256::digest(refresh.as_bytes()).as_slice()])?;
            tx.execute("INSERT INTO refresh_credential_scope (id, endpoint, account) VALUES (1, ?1, ?2) ON CONFLICT(id) DO UPDATE SET endpoint = excluded.endpoint, account = excluded.account", params![endpoint, account])?;
            Ok(())
        })
    }

    /// A session of the web app, whose page keeps the tokens: only the account is
    /// written, so that its spaces can be remembered. As with
    /// [`Self::start_refresh_session`], the new session answers an ended one.
    pub(crate) fn start_web_session(&self, endpoint: &str, account: &str) -> Result<()> {
        anyhow::ensure!(self.has_key(), "encrypted cache is required for a session");
        anyhow::ensure!(!account.trim().is_empty(), "the account is required");
        self.write(|tx| {
            tx.execute("UPDATE space_sync_status SET stopped_reason = NULL WHERE stopped_reason = 'session_ended'", [])?;
            tx.execute("INSERT INTO refresh_credential_scope (id, endpoint, account) VALUES (1, ?1, ?2) ON CONFLICT(id) DO UPDATE SET endpoint = excluded.endpoint, account = excluded.account", params![endpoint, account])?;
            Ok(())
        })
    }

    /// Bind credential state to an endpoint before selecting or sending tokens.
    /// Legacy rows may only be claimed using an exact trusted generation anchor.
    pub(crate) fn bind_refresh_scope(
        &self,
        endpoint: &str,
        trusted_token: &str,
        account: Option<&str>,
    ) -> Result<()> {
        self.write(|tx| {
            let scope: Option<(String, Option<String>)> = tx
                .query_row(
                    "SELECT endpoint, account FROM refresh_credential_scope WHERE id = 1",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            // Account attribution is established by desktop fresh signin/startup.
            // Unattributed FRB caches retain their existing lifecycle; the desktop
            // guard must not reinterpret mobile login or backend switches.
            if account.is_none() && scope.as_ref().is_none_or(|(_, stored)| stored.is_none()) {
                return Ok(());
            }
            if let Some((stored_endpoint, stored_account)) = &scope {
                anyhow::ensure!(
                    stored_endpoint == endpoint,
                    "refresh cache endpoint does not match configured endpoint"
                );
                if let (Some(stored), Some(supplied)) = (stored_account, account) {
                    anyhow::ensure!(
                        stored == supplied,
                        "refresh cache account does not match stored account"
                    );
                }
            }
            // Every desktop selection needs an exact generation anchor. Unknown
            // older tokens must never be retried with a new id (account-wide reuse).
            {
                let current: Option<(String, Vec<u8>)> = tx.query_row("SELECT refresh_token, previous_refresh_hash FROM runtime_credentials WHERE id = 1", [], |row| Ok((row.get(0)?, row.get(1)?))).optional()?;
                let pending: Option<Vec<u8>> = tx
                    .query_row(
                        "SELECT refresh_token_hash FROM refresh_rotation_attempt WHERE id = 1",
                        [],
                        |row| row.get(0),
                    )
                    .optional()?;
                let hash = Sha256::digest(trusted_token.as_bytes());
                let current_anchored = current.as_ref().is_none_or(|(token, previous)| {
                    token == trusted_token || previous.as_slice() == hash.as_slice()
                });
                let pending_anchored = pending.as_ref().is_none_or(|value| {
                    value.as_slice() == hash.as_slice()
                        || current.as_ref().is_some_and(|(token, _)| {
                            value.as_slice() == Sha256::digest(token.as_bytes()).as_slice()
                        })
                });
                anyhow::ensure!(
                    current_anchored && pending_anchored,
                    "legacy refresh cache has no trusted credential anchor"
                );
                tx.execute("INSERT INTO refresh_credential_scope (id, endpoint, account) VALUES (1, ?1, ?2) ON CONFLICT(id) DO UPDATE SET account = COALESCE(excluded.account, refresh_credential_scope.account)", params![endpoint, account])?;
            }
            Ok(())
        })
    }

    /// Recovers a refresh rotation only when the caller supplied either the
    /// stored token or its immediate predecessor. This prevents credentials
    /// from a previous account on the same backend/cache path being reused.
    pub(crate) fn recover_rotated_credentials(
        &self,
        supplied_refresh_token: Option<&str>,
    ) -> Result<Option<(String, String)>> {
        let Some(supplied) = supplied_refresh_token else {
            return Ok(None);
        };
        let row = self.read(|conn| {
            Ok(conn.query_row(
                "SELECT access_token, refresh_token, previous_refresh_hash FROM runtime_credentials WHERE id = 1",
                [],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Vec<u8>>(2)?,
                    ))
                },
            )
            .optional()?)
        })?;
        let Some((access_token, refresh_token, previous_hash)) = row else {
            return Ok(None);
        };
        let supplied_hash = Sha256::digest(supplied.as_bytes());
        if refresh_token == supplied || supplied_hash.as_slice() == previous_hash.as_slice() {
            Ok(Some((access_token, refresh_token)))
        } else {
            Ok(None)
        }
    }

    pub(crate) fn has_runtime_credentials(&self) -> Result<bool> {
        self.read(|conn| {
            Ok(conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM runtime_credentials WHERE id = 1)",
                [],
                |row| row.get(0),
            )?)
        })
    }

    /// Durably commits a rotated credential pair before the protected request
    /// is retried. The cache is SQLCipher-protected whenever auth persistence is
    /// enabled by desktop/mobile clients.
    pub(crate) fn store_rotated_credentials(
        &self,
        previous_refresh_token: &str,
        access_token: &str,
        refresh_token: &str,
    ) -> Result<()> {
        anyhow::ensure!(
            self.has_key(),
            "encrypted cache is required for token rotation"
        );
        self.write(|transaction| {
            transaction.execute(
                r#"
            INSERT INTO runtime_credentials (
                id, access_token, refresh_token, previous_refresh_hash
            ) VALUES (1, ?1, ?2, ?3)
            ON CONFLICT(id) DO UPDATE SET
                access_token = excluded.access_token,
                refresh_token = excluded.refresh_token,
                previous_refresh_hash = excluded.previous_refresh_hash
            "#,
                params![
                    access_token,
                    refresh_token,
                    Sha256::digest(previous_refresh_token.as_bytes()).as_slice(),
                ],
            )?;
            transaction.execute(
                "DELETE FROM refresh_rotation_attempt WHERE id = 1 AND refresh_token_hash = ?1",
                params![Sha256::digest(previous_refresh_token.as_bytes()).as_slice()],
            )?;
            Ok(())
        })
    }

    /// Returns one crash-stable random identity for rotating this exact token.
    /// The row is committed before any network request is sent and is retained
    /// until the matching replacement credentials are durably committed.
    pub(crate) fn begin_refresh_rotation(&self, refresh_token: &str) -> Result<Uuid> {
        self.begin_refresh_rotation_with_fallback(refresh_token, Uuid::new_v4())
    }

    pub(crate) fn begin_refresh_rotation_with_fallback(
        &self,
        refresh_token: &str,
        fallback: Uuid,
    ) -> Result<Uuid> {
        anyhow::ensure!(
            self.has_key(),
            "encrypted cache is required for token rotation"
        );
        let token_hash = Sha256::digest(refresh_token.as_bytes()).to_vec();
        self.write(|transaction| {
            let existing: Option<(Vec<u8>, String)> = transaction
                .query_row(
                    "SELECT refresh_token_hash, rotation_request_id FROM refresh_rotation_attempt WHERE id = 1",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            if let Some((stored_hash, request_id)) = existing
                && stored_hash == token_hash
            {
                let request_id = Uuid::parse_str(&request_id)
                    .context("parse persisted refresh rotation request id")?;
                return Ok(request_id);
            }

            let request_id = fallback;
            transaction.execute(
                r#"
                INSERT INTO refresh_rotation_attempt (id, refresh_token_hash, rotation_request_id)
                VALUES (1, ?1, ?2)
                ON CONFLICT(id) DO UPDATE SET
                    refresh_token_hash = excluded.refresh_token_hash,
                    rotation_request_id = excluded.rotation_request_id
                "#,
                params![token_hash, request_id.to_string()],
            )?;
            Ok(request_id)
        })
    }

    pub(crate) fn clear_runtime_credentials(&self) -> Result<()> {
        self.write(|transaction| {
            // The keys of the account that is leaving go first: the scope that names
            // the account is deleted below.
            let account = scope_account(transaction)?;
            transaction.execute(
                "DELETE FROM remembered_spaces WHERE account = ?1",
                params![account],
            )?;
            transaction.execute("DELETE FROM runtime_credentials WHERE id = 1", [])?;
            transaction.execute("DELETE FROM refresh_credential_scope WHERE id = 1", [])?;
            transaction.execute("DELETE FROM refresh_rotation_attempt WHERE id = 1", [])?;
            Ok(())
        })
    }

    /// Inserts/updates a resource using LWW timestamp semantics.
    #[cfg(test)]
    pub(crate) fn upsert_lww(&self, resource: &LocalResource) -> Result<UpsertOutcome> {
        self.write(|transaction| {
            let table = resource.kind.table_name();
            let payload_col = resource.kind.payload_column();

            let select_sql = format!(
                "SELECT updated_at_ms FROM {table} WHERE collection_id = ?1 AND resource_id = ?2"
            );
            let current_ts: Option<i64> = transaction
                .query_row(
                    &select_sql,
                    params![resource.collection_id, resource.resource_id],
                    |row| row.get::<_, i64>(0),
                )
                .optional()?;

            if let Some(existing) = current_ts {
                if resource.updated_at_ms < existing {
                    return Ok(UpsertOutcome::IgnoredStale);
                }
                let update_sql = format!(
                    "UPDATE {table} SET {payload_col} = ?1, etag = ?2, updated_at_ms = ?3 WHERE collection_id = ?4 AND resource_id = ?5"
                );
                transaction.execute(
                    &update_sql,
                    params![
                        resource.payload,
                        resource.etag,
                        resource.updated_at_ms,
                        resource.collection_id,
                        resource.resource_id
                    ],
                )?;
                record_dav_change(transaction, resource, false)?;
                return Ok(UpsertOutcome::Updated);
            }

            let insert_sql = format!(
                "INSERT INTO {table} (collection_id, resource_id, {payload_col}, etag, updated_at_ms) VALUES (?1, ?2, ?3, ?4, ?5)"
            );
            transaction.execute(
                &insert_sql,
                params![
                    resource.collection_id,
                    resource.resource_id,
                    resource.payload,
                    resource.etag,
                    resource.updated_at_ms
                ],
            )?;
            record_dav_change(transaction, resource, false)?;
            Ok(UpsertOutcome::Inserted)
        })
    }

    /// Returns all resources for the specified collection/kind.
    pub(crate) fn list_resources(
        &self,
        kind: DavResourceKind,
        collection_id: &str,
    ) -> Result<Vec<LocalResource>> {
        self.read(|conn| {
            let table = kind.table_name();
            let payload_col = kind.payload_column();
            let query = format!(
                "SELECT resource_id, {payload_col}, etag, updated_at_ms FROM {table} WHERE collection_id = ?1 ORDER BY resource_id"
            );

            let mut stmt = conn.prepare(&query)?;
            let rows = stmt.query_map(params![collection_id], |row| {
                Ok(LocalResource {
                    kind,
                    collection_id: collection_id.to_string(),
                    resource_id: row.get(0)?,
                    payload: row.get(1)?,
                    etag: row.get(2)?,
                    updated_at_ms: row.get(3)?,
                })
        })?;

        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
        })
    }

    /// Returns a single resource row for the specified key.
    #[cfg(any(test, feature = "local-bridge"))]
    pub(crate) fn get_resource(
        &self,
        kind: DavResourceKind,
        collection_id: &str,
        resource_id: &str,
    ) -> Result<Option<LocalResource>> {
        self.read(|conn| get_resource(conn, kind, collection_id, resource_id))
    }

    pub(crate) fn load_last_seq(&self, scope: &str) -> Result<u64> {
        self.read(|conn| load_last_seq(conn, scope))
    }

    #[cfg(test)]
    pub(crate) fn advance_last_seq(&self, scope: &str, seq: u64) -> Result<()> {
        self.write(|tx| advance_last_seq(tx, scope, seq))
    }

    #[cfg(test)]
    pub(crate) fn load_operation_state(
        &self,
        collection_id: &str,
        client_op_id: Uuid,
    ) -> Result<Option<CachedOperationState>> {
        self.read(|conn| load_operation_state(conn, collection_id, client_op_id))
    }

    pub(crate) fn list_materialized_head_states(
        &self,
        collection_id: &str,
    ) -> Result<Vec<CachedOperationState>> {
        self.read(|conn| {
            let mut statement = conn.prepare(
                r#"
            SELECT state.client_op_id, state.collection_id, state.stream_id,
                   state.logical_resource_id, state.materialized_resource_id,
                   state.resource_kind, state.payload, state.deleted, state.space_seq,
                   state.parent_operation_id, state.seed_projection_resource_id
            FROM operation_states state
            JOIN resource_heads head
              ON head.collection_id = state.collection_id
             AND head.resource_id = state.materialized_resource_id
             AND head.client_op_id = state.client_op_id
            WHERE state.collection_id = ?1
            ORDER BY state.stream_id, state.materialized_resource_id
            "#,
            )?;
            statement
                .query_map(params![collection_id], map_operation_state)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(Into::into)
        })
    }

    /// The state of every item as the server knows it, without the items this device
    /// knows only in part. Branches are found and named without the unsent edits, so
    /// the names are those on the other devices.
    pub(crate) fn list_confirmed_items(
        &self,
        space_id: Uuid,
        through_space_seq: u64,
    ) -> Result<Vec<ConfirmedItem>> {
        self.read(|conn| confirmed_items(conn, space_id, through_space_seq))
    }

    /// What a key rotation of a space sends, read at once in one read transaction:
    /// how far its log has been received (`base`), its confirmed items through
    /// `base`, and the items known only in part through `base`. Nothing written
    /// meanwhile can give the two lists different bases.
    pub(crate) fn rotation_inputs(
        &self,
        space_id: Uuid,
        scope: &str,
    ) -> Result<(u64, Vec<ConfirmedItem>, Vec<Uuid>)> {
        self.read(|conn| {
            let read = conn.unchecked_transaction()?;
            let base = load_last_seq(&read, scope)?;
            let items = confirmed_items(&read, space_id, base)?;
            let quarantined = quarantined_streams(&read, space_id, base)?;
            read.finish()?;
            Ok((base, items, quarantined))
        })
    }

    #[cfg(feature = "local-bridge")]
    pub(crate) fn latest_dav_revision(
        &self,
        kind: DavResourceKind,
        collection_id: &str,
    ) -> Result<u64> {
        self.read(|conn| {
            let revision: Option<i64> = conn.query_row(
                "SELECT MAX(revision) FROM dav_changes WHERE resource_kind = ?1 AND collection_id = ?2",
                params![kind.route_prefix(), collection_id],
                |row| row.get(0),
            )?;
            Ok(revision.unwrap_or(0).max(0) as u64)
        })
    }

    #[cfg(feature = "local-bridge")]
    pub(crate) fn list_dav_changes_since(
        &self,
        kind: DavResourceKind,
        collection_id: &str,
        revision: u64,
    ) -> Result<Vec<DavChange>> {
        self.read(|conn| {
            let mut statement = conn.prepare(
                r#"
            SELECT revision, resource_id, deleted
            FROM dav_changes
            WHERE resource_kind = ?1 AND collection_id = ?2 AND revision > ?3
            ORDER BY revision ASC
            "#,
            )?;
            let rows = statement.query_map(
                params![kind.route_prefix(), collection_id, revision as i64],
                |row| {
                    Ok(DavChange {
                        revision: row.get::<_, i64>(0)?.max(0) as u64,
                        resource_id: row.get(1)?,
                        deleted: row.get::<_, i64>(2)? != 0,
                    })
                },
            )?;
            let mut changes = Vec::new();
            for row in rows {
                changes.push(row?);
            }
            Ok(changes)
        })
    }

    #[cfg(test)]
    pub(crate) fn list_queued_operations(&self) -> Result<Vec<OperationEnvelopeV1>> {
        self.read(|conn| {
            let mut statement =
                conn.prepare("SELECT envelope FROM operation_outbox ORDER BY queue_order ASC")?;
            let rows = statement.query_map([], |row| row.get::<_, Vec<u8>>(0))?;
            let mut operations = Vec::new();
            for row in rows {
                operations
                    .push(rmp_serde::from_slice(&row?).context("decode operation outbox item")?);
            }
            Ok(operations)
        })
    }

    /// The items that a key rotation has to report instead of sending a snapshot.
    pub(crate) fn quarantined_stream_ids(
        &self,
        space_id: Uuid,
        through_space_seq: u64,
    ) -> Result<Vec<Uuid>> {
        self.read(|conn| quarantined_streams(conn, space_id, through_space_seq))
    }

    #[cfg(test)]
    pub(crate) fn quarantined_reason(
        &self,
        space_id: Uuid,
        client_op_id: Uuid,
    ) -> Result<Option<String>> {
        self.read(|conn| {
            conn.query_row(
                "SELECT reason_code FROM quarantined_operations WHERE space_id = ?1 AND client_op_id = ?2",
                params![space_id.to_string(), client_op_id.to_string()],
                |row| row.get(0),
            )
            .optional()
            .map_err(Into::into)
        })
    }
}

// Building blocks for transactions that span several tables. They never open a
// transaction of their own.

/// See [`LocalCache::list_confirmed_items`].
fn confirmed_items(
    conn: &Connection,
    space_id: Uuid,
    through_space_seq: u64,
) -> Result<Vec<ConfirmedItem>> {
    let collection_id = &space_id.to_string();
    let incomplete = incomplete_streams(conn, space_id, through_space_seq)?;
    let mut statement = conn.prepare(
        r#"
            SELECT client_op_id, parent_operation_id, seed_projection_resource_id,
                   stream_id, logical_resource_id
            FROM operation_states
            WHERE collection_id = ?1 AND space_seq > 0
            ORDER BY space_seq
            "#,
    )?;
    let mut rows = statement.query([collection_id])?;
    // The name comes from the newest version, as after replaying the log.
    let mut streams = BTreeMap::<Uuid, (String, Vec<PimBranchNodeV1>)>::new();
    while let Some(row) = rows.next()? {
        let node = map_branch_node(row)?;
        let stream_id = uuid_column(3, &row.get::<_, String>(3)?)?;
        if incomplete.contains(&stream_id) {
            continue;
        }
        let (name, nodes) = streams.entry(stream_id).or_default();
        *name = row.get(4)?;
        nodes.push(node);
    }
    streams
        .into_iter()
        .map(|(stream_id, (name, nodes))| {
            let mut branches = Vec::new();
            for branch in assign_pim_branches(&name, &nodes)? {
                if !branch.head {
                    continue;
                }
                let mut head = load_operation_state(conn, collection_id, branch.operation_id)?
                    .context("PIM branch head operation is missing")?;
                head.materialized_resource_id = branch.projection_resource_id;
                branches.push(head);
            }
            branches.sort_by(|a, b| a.materialized_resource_id.cmp(&b.materialized_resource_id));
            let mut last_content = None;
            if branches.iter().all(|branch| branch.deleted) {
                for node in nodes.iter().rev() {
                    let version = load_operation_state(conn, collection_id, node.operation_id)?;
                    last_content = version.filter(|version| version.payload.is_some());
                    if last_content.is_some() {
                        break;
                    }
                }
            }
            Ok(ConfirmedItem {
                stream_id,
                branches,
                last_content,
            })
        })
        .collect()
}

/// See [`LocalCache::quarantined_stream_ids`].
fn quarantined_streams(
    conn: &Connection,
    space_id: Uuid,
    through_space_seq: u64,
) -> Result<Vec<Uuid>> {
    let mut streams = Vec::from_iter(incomplete_streams(conn, space_id, through_space_seq)?);
    streams.sort_unstable();
    Ok(streams)
}

/// Reads `sync_cursors.last_seq_id` for a workspace scope.
pub(super) fn load_last_seq(conn: &Connection, scope: &str) -> Result<u64> {
    let scope = normalize_sync_scope(scope);
    let value: Option<i64> = conn
        .query_row(
            "SELECT last_seq_id FROM sync_cursors WHERE scope = ?1",
            params![scope],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(value) = value {
        return Ok(value.max(0) as u64);
    }
    if scope == DEFAULT_SYNC_SCOPE {
        let legacy_value: i64 = conn.query_row(
            "SELECT last_seq_id FROM sync_state WHERE id = 1",
            [],
            |row| row.get(0),
        )?;
        return Ok(legacy_value.max(0) as u64);
    }
    Ok(0)
}

/// Raises a cursor and never moves it backwards: a membership boundary or a page
/// applied a second time may be older than what is already stored.
pub(super) fn advance_last_seq(conn: &Connection, scope: &str, seq: u64) -> Result<()> {
    conn.execute(
        r#"
        INSERT INTO sync_cursors (scope, last_seq_id)
        VALUES (?1, ?2)
        ON CONFLICT(scope) DO UPDATE SET
            last_seq_id = MAX(sync_cursors.last_seq_id, excluded.last_seq_id)
        "#,
        params![
            normalize_sync_scope(scope),
            i64::try_from(seq).unwrap_or(i64::MAX)
        ],
    )?;
    Ok(())
}

/// Raises the cursor of a space without pulling the log in between, and remembers
/// how far. A device that has already pulled that far skips nothing.
pub(super) fn skip_log(conn: &Connection, space_id: Uuid, through_seq: u64) -> Result<()> {
    let scope = sync_scope(space_id);
    if through_seq <= load_last_seq(conn, &scope)? {
        return Ok(());
    }
    conn.execute(
        r#"
        INSERT INTO skipped_log (space_id, through_seq) VALUES (?1, ?2)
        ON CONFLICT(space_id) DO UPDATE SET through_seq = excluded.through_seq
        "#,
        params![
            space_id.to_string(),
            i64::try_from(through_seq).unwrap_or(i64::MAX)
        ],
    )?;
    advance_last_seq(conn, &scope, through_seq)
}

/// Where the last skipped part of a space's log ends, if there was one.
pub(super) fn load_skipped_through(conn: &Connection, space_id: Uuid) -> Result<Option<u64>> {
    let through: Option<i64> = conn
        .query_row(
            "SELECT through_seq FROM skipped_log WHERE space_id = ?1",
            [space_id.to_string()],
            |row| row.get(0),
        )
        .optional()?;
    Ok(through.map(|through| through.max(0) as u64))
}

/// Records that the whole log of a space was received with `key_epoch`.
pub(super) fn store_synced(
    conn: &Connection,
    space_id: Uuid,
    key_epoch: u32,
    now_ms: i64,
) -> Result<()> {
    conn.execute(
        r#"
        INSERT INTO space_sync_status (space_id, synced_epoch, synced_at_ms, stopped_reason)
        VALUES (?1, ?2, ?3, NULL)
        ON CONFLICT(space_id) DO UPDATE SET
            synced_epoch = excluded.synced_epoch,
            synced_at_ms = excluded.synced_at_ms,
            stopped_reason = NULL
        "#,
        params![space_id.to_string(), key_epoch, now_ms],
    )?;
    Ok(())
}

/// Records why a space stopped. When it was last complete stays known.
pub(super) fn store_stopped(
    conn: &Connection,
    space_id: Uuid,
    reason: SyncStopReason,
) -> Result<()> {
    conn.execute(
        r#"
        INSERT INTO space_sync_status (space_id, stopped_reason) VALUES (?1, ?2)
        ON CONFLICT(space_id) DO UPDATE SET stopped_reason = excluded.stopped_reason
        "#,
        params![space_id.to_string(), reason.as_str()],
    )?;
    Ok(())
}

/// What the server charges a row of the log beside the row's nonce, ciphertext and
/// signature (`OPERATION_STORAGE_OVERHEAD_BYTES` of the server).
pub(super) const OPERATION_STORAGE_OVERHEAD_BYTES: i64 = 192;

/// Stores what an answer that arrived at `received_at_ms` says about a space's log, in
/// place of what an earlier one said. Not compared by time: a clock set back would keep
/// a stale answer for as long. SQLite holds no number above `i64::MAX`, and no log comes
/// near it: a larger one is kept as that.
pub(super) fn store_space_storage(
    conn: &Connection,
    space_id: Uuid,
    usage: &CloudStorageUsage,
    received_at_ms: i64,
) -> Result<()> {
    let clamped = |value: u64| i64::try_from(value).unwrap_or(i64::MAX);
    conn.execute(
        r#"
        INSERT INTO space_storage (space_id, space_used, space_soft, account_state, updated_at_ms)
        VALUES (?1, ?2, ?3, ?4, ?5)
        ON CONFLICT(space_id) DO UPDATE SET
            space_used = excluded.space_used,
            space_soft = excluded.space_soft,
            account_state = excluded.account_state,
            updated_at_ms = excluded.updated_at_ms
        "#,
        params![
            space_id.to_string(),
            clamped(usage.space_used_bytes),
            clamped(usage.space_soft_limit_bytes),
            usage.account_state,
            received_at_ms
        ],
    )?;
    Ok(())
}

pub(super) fn load_space_storage(
    conn: &Connection,
    space_id: Uuid,
) -> Result<Option<SpaceStorage>> {
    let storage = conn
        .query_row(
            "SELECT space_used, space_soft, account_state, updated_at_ms FROM space_storage WHERE space_id = ?1",
            [space_id.to_string()],
            |row| {
                Ok(SpaceStorage {
                    space_used: row.get::<_, i64>(0)?.max(0) as u64,
                    space_soft: row.get::<_, i64>(1)?.max(0) as u64,
                    account_state: row.get(2)?,
                    updated_at_ms: row.get(3)?,
                })
            },
        )
        .optional()?;
    Ok(storage)
}

/// At least what the server will charge for the space's edits that wait to be sent,
/// whoever signed them: the whole stored envelope of each, which holds its nonce,
/// ciphertext and signature, and the server's overhead per row. Nothing is decoded.
pub(super) fn unsent_charge(conn: &Connection, space_id: Uuid) -> Result<u64> {
    let charge: i64 = conn.query_row(
        "SELECT COALESCE(SUM(length(envelope) + ?2), 0) FROM operation_outbox WHERE space_id = ?1",
        params![space_id.to_string(), OPERATION_STORAGE_OVERHEAD_BYTES],
        |row| row.get(0),
    )?;
    Ok(charge.max(0) as u64)
}

/// Refuses a new or changed item before anything is written when the owner's account
/// is over its soft limit, or when the space's log would be with the edits that wait to
/// be sent: a device without a network must not queue more than the room that is left.
/// Without any answer about the space, it is allowed.
pub(super) fn ensure_room(conn: &Connection, space_id: Uuid) -> Result<()> {
    let Some(storage) = load_space_storage(conn, space_id)? else {
        return Ok(());
    };
    // A new space would not escape the account's limit, so this is said first.
    if storage.account_state != "ok" {
        return Err(SpaceFull::OwnerAccount.into());
    }
    let unsent = unsent_charge(conn, space_id)?;
    if storage.space_used.saturating_add(unsent) >= storage.space_soft {
        return Err(SpaceFull::Space.into());
    }
    Ok(())
}

pub(super) fn load_synced_epoch(conn: &Connection, space_id: Uuid) -> Result<Option<u32>> {
    let epoch = conn
        .query_row(
            "SELECT synced_epoch FROM space_sync_status WHERE space_id = ?1",
            [space_id.to_string()],
            |row| row.get(0),
        )
        .optional()?;
    Ok(epoch.flatten())
}

/// The status of the `registered` spaces and of the others that have queued edits.
pub(super) fn space_statuses(
    conn: &Connection,
    registered: &BTreeSet<Uuid>,
    author: Option<Uuid>,
) -> Result<Vec<SpaceStatus>> {
    let unknown = |space_id: Uuid| SpaceStatus {
        space_id,
        available: registered.contains(&space_id),
        synced_at_ms: None,
        stopped: None,
        pending: 0,
        blocked: 0,
        waiting_for_keys: 0,
    };
    let mut statuses = registered
        .iter()
        .map(|space_id| (*space_id, unknown(*space_id)))
        .collect::<BTreeMap<_, _>>();
    // Only this device's edits are counted, in SQL and without a look at them: the cache
    // is shared by the accounts of the phone. Without an identity nothing is counted.
    let mut statement = conn.prepare(
        r#"
        SELECT queued.space_id, held.state, count(*) FROM operation_outbox queued
        JOIN outbox_authors written
          ON written.space_id = queued.space_id AND written.client_op_id = queued.client_op_id
        LEFT JOIN outbox_holds held
          ON held.space_id = queued.space_id AND held.client_op_id = queued.client_op_id
        WHERE written.author_device_id = ?1
        GROUP BY queued.space_id, held.state
        "#,
    )?;
    let mut rows = statement.query(params![author.map(|author| author.to_string())])?;
    while let Some(row) = rows.next()? {
        let space_id = uuid_column(0, &row.get::<_, String>(0)?)?;
        let status = statuses
            .entry(space_id)
            .or_insert_with(|| unknown(space_id));
        let count: u32 = row.get(2)?;
        match row.get::<_, Option<HoldState>>(1)? {
            None => status.pending += count,
            Some(HoldState::Blocked) => status.blocked += count,
            Some(HoldState::WaitingForKeys) => status.waiting_for_keys += count,
        }
    }
    let mut statement =
        conn.prepare("SELECT space_id, synced_at_ms, stopped_reason FROM space_sync_status")?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let space_id = uuid_column(0, &row.get::<_, String>(0)?)?;
        if let Some(status) = statuses.get_mut(&space_id) {
            status.synced_at_ms = row.get(1)?;
            let stopped: Option<String> = row.get(2)?;
            status.stopped = stopped.as_deref().and_then(SyncStopReason::parse);
        }
    }
    Ok(statuses.into_values().collect())
}

/// How many items of a space have a branch that is not deleted, and how many branches
/// are deleted: what the item list and the trash show.
pub(super) fn item_count(conn: &Connection, space_id: Uuid) -> Result<ItemCount> {
    let (items, deleted) = conn.query_row(
        r#"
        SELECT count(DISTINCT CASE WHEN state.deleted = 0 THEN state.stream_id END),
               count(CASE WHEN state.deleted = 1 THEN 1 END)
        FROM operation_states state
        JOIN resource_heads head
          ON head.collection_id = state.collection_id
         AND head.resource_id = state.materialized_resource_id
         AND head.client_op_id = state.client_op_id
        WHERE state.collection_id = ?1
        "#,
        [space_id.to_string()],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    Ok(ItemCount {
        space_id,
        items,
        deleted,
    })
}

/// The streams whose state at `through_space_seq` this device knows only in part:
/// something in quarantine, or a skipped part of the log, is newer than the last
/// snapshot. Sent as the full state, they would erase versions on other devices.
fn incomplete_streams(
    conn: &Connection,
    space_id: Uuid,
    through_space_seq: u64,
) -> Result<HashSet<Uuid>> {
    let collection_id = space_id.to_string();
    let mut streams = HashSet::new();
    let mut statement = conn.prepare(
        "SELECT envelope, space_seq FROM quarantined_operations WHERE space_id = ?1 AND space_seq <= ?2",
    )?;
    let mut rows = statement.query(params![
        collection_id,
        i64::try_from(through_space_seq).unwrap_or(i64::MAX)
    ])?;
    while let Some(row) = rows.next()? {
        let envelope: OperationEnvelopeV1 = rmp_serde::from_slice(&row.get::<_, Vec<u8>>(0)?)
            .context("decode quarantined envelope")?;
        let space_seq = row.get::<_, i64>(1)?.max(0) as u64;
        if !is_covered(conn, &collection_id, envelope.stream_id, space_seq)? {
            streams.insert(envelope.stream_id);
        }
    }
    if let Some(skipped_through) = load_skipped_through(conn, space_id)? {
        let mut statement = conn.prepare(
            r#"
            SELECT DISTINCT state.stream_id FROM operation_states state
            LEFT JOIN stream_checkpoints checkpoint
              ON checkpoint.collection_id = state.collection_id
             AND checkpoint.stream_id = state.stream_id
            WHERE state.collection_id = ?1 AND state.space_seq BETWEEN 1 AND ?2
              AND COALESCE(checkpoint.covers_through_seq, 0) < ?2
            "#,
        )?;
        let through = i64::try_from(skipped_through).unwrap_or(i64::MAX);
        let skipped = statement.query_map(params![collection_id, through], |row| {
            uuid_column(0, &row.get::<_, String>(0)?)
        })?;
        for stream_id in skipped {
            streams.insert(stream_id?);
        }
    }
    Ok(streams)
}

/// Persists an authenticated but unusable envelope so one poisoned entry
/// cannot permanently block the space cursor. The local database is
/// encrypted in production and no decrypted payload is retained here.
pub(super) fn quarantine_operation(
    conn: &Connection,
    envelope: &OperationEnvelopeV1,
    space_seq: u64,
    reason_code: &str,
) -> Result<()> {
    let encoded = rmp_serde::to_vec_named(envelope).context("encode quarantined envelope")?;
    let quarantined_at_ms = super::rt::now_unix_ms();
    conn.execute(
        r#"
        INSERT INTO quarantined_operations (
            space_id, client_op_id, space_seq, reason_code, envelope, quarantined_at_ms
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
        ON CONFLICT(space_id, client_op_id) DO UPDATE SET
            space_seq = MAX(quarantined_operations.space_seq, excluded.space_seq),
            reason_code = excluded.reason_code,
            envelope = excluded.envelope,
            quarantined_at_ms = excluded.quarantined_at_ms
        "#,
        params![
            envelope.space_id.to_string(),
            envelope.client_op_id.to_string(),
            i64::try_from(space_seq).unwrap_or(i64::MAX),
            reason_code,
            encoded,
            quarantined_at_ms,
        ],
    )?;
    Ok(())
}

pub(super) fn quarantined_operations(
    conn: &Connection,
    space_id: Uuid,
) -> Result<Vec<(OperationEnvelopeV1, u64, String)>> {
    let mut statement = conn.prepare(
        "SELECT envelope, space_seq, reason_code FROM quarantined_operations WHERE space_id = ?1 ORDER BY space_seq, client_op_id",
    )?;
    let rows = statement.query_map([space_id.to_string()], |row| {
        Ok((
            row.get::<_, Vec<u8>>(0)?,
            row.get::<_, i64>(1)?,
            row.get(2)?,
        ))
    })?;
    let mut operations = Vec::new();
    for row in rows {
        let (encoded, space_seq, reason_code) = row?;
        match rmp_serde::from_slice(&encoded) {
            Ok(envelope) => operations.push((envelope, space_seq.max(0) as u64, reason_code)),
            // It stays quarantined. Failing here would stop the whole space.
            Err(error) => tracing::warn!(%space_id, %error, "skipped an unreadable quarantine row"),
        }
    }
    Ok(operations)
}

pub(super) fn remove_quarantined_operation(
    conn: &Connection,
    space_id: Uuid,
    client_op_id: Uuid,
) -> Result<()> {
    conn.execute(
        "DELETE FROM quarantined_operations WHERE space_id = ?1 AND client_op_id = ?2",
        params![space_id.to_string(), client_op_id.to_string()],
    )?;
    Ok(())
}

pub(super) fn get_resource(
    conn: &Connection,
    kind: DavResourceKind,
    collection_id: &str,
    resource_id: &str,
) -> Result<Option<LocalResource>> {
    let table = kind.table_name();
    let payload_col = kind.payload_column();
    let query = format!(
        "SELECT {payload_col}, etag, updated_at_ms FROM {table} WHERE collection_id = ?1 AND resource_id = ?2"
    );
    let row = conn
        .query_row(&query, params![collection_id, resource_id], |row| {
            Ok(LocalResource {
                kind,
                collection_id: collection_id.to_string(),
                resource_id: resource_id.to_string(),
                payload: row.get(0)?,
                etag: row.get(1)?,
                updated_at_ms: row.get(2)?,
            })
        })
        .optional()?;
    Ok(row)
}

pub(super) fn load_resource_head(
    conn: &Connection,
    collection_id: &str,
    resource_id: &str,
) -> Result<Option<Uuid>> {
    let value: Option<String> = conn
        .query_row(
            "SELECT client_op_id FROM resource_heads WHERE collection_id = ?1 AND resource_id = ?2",
            params![collection_id, resource_id],
            |row| row.get(0),
        )
        .optional()?;
    value
        .map(|value| Uuid::parse_str(&value).context("invalid cached operation head"))
        .transpose()
}

pub(super) fn load_operation_state(
    conn: &Connection,
    collection_id: &str,
    client_op_id: Uuid,
) -> Result<Option<CachedOperationState>> {
    conn.query_row(
        r#"
        SELECT client_op_id, collection_id, stream_id, logical_resource_id,
               materialized_resource_id, resource_kind, payload, deleted, space_seq,
               parent_operation_id, seed_projection_resource_id
        FROM operation_states WHERE collection_id = ?1 AND client_op_id = ?2
        "#,
        params![collection_id, client_op_id.to_string()],
        map_operation_state,
    )
    .optional()
    .map_err(Into::into)
}

/// Any version of a stream that has contents.
pub(super) fn load_live_version(
    conn: &Connection,
    collection_id: &str,
    stream_id: Uuid,
) -> Result<Option<CachedOperationState>> {
    let operation_id: Option<String> = conn
        .query_row(
            "SELECT client_op_id FROM operation_states WHERE collection_id = ?1 AND stream_id = ?2 AND deleted = 0 AND payload IS NOT NULL LIMIT 1",
            params![collection_id, stream_id.to_string()],
            |row| row.get(0),
        )
        .optional()?;
    let Some(operation_id) = operation_id else {
        return Ok(None);
    };
    load_operation_state(conn, collection_id, uuid_column(0, &operation_id)?)
}

pub(super) fn store_resource_head(
    conn: &Connection,
    collection_id: &str,
    resource_id: &str,
    client_op_id: Uuid,
) -> Result<()> {
    conn.execute(
        r#"
        INSERT INTO resource_heads (collection_id, resource_id, client_op_id)
        VALUES (?1, ?2, ?3)
        ON CONFLICT(collection_id, resource_id) DO UPDATE SET
            client_op_id = excluded.client_op_id
        WHERE resource_heads.client_op_id != excluded.client_op_id
        "#,
        params![collection_id, resource_id, client_op_id.to_string()],
    )?;
    Ok(())
}

/// Records the server position of an operation. A stored position never goes down.
pub(super) fn acknowledge_operation(
    conn: &Connection,
    collection_id: &str,
    client_op_id: Uuid,
    space_seq: u64,
) -> Result<()> {
    conn.execute(
        "UPDATE operation_states SET space_seq = MAX(space_seq, ?3) WHERE collection_id = ?1 AND client_op_id = ?2",
        params![
            collection_id,
            client_op_id.to_string(),
            i64::try_from(space_seq).unwrap_or(i64::MAX)
        ],
    )?;
    Ok(())
}

/// The position covered by the newest snapshot of a stream, if there was one.
pub(super) fn load_checkpoint(
    conn: &Connection,
    collection_id: &str,
    stream_id: Uuid,
) -> Result<Option<u64>> {
    let covered: Option<i64> = conn
        .query_row(
            "SELECT covers_through_seq FROM stream_checkpoints WHERE collection_id = ?1 AND stream_id = ?2",
            params![collection_id, stream_id.to_string()],
            |row| row.get(0),
        )
        .optional()?;
    Ok(covered.map(|covered| covered.max(0) as u64))
}

/// Whether the newest snapshot of a stream contains what happened at `space_seq`.
pub(super) fn is_covered(
    conn: &Connection,
    collection_id: &str,
    stream_id: Uuid,
    space_seq: u64,
) -> Result<bool> {
    let covered = load_checkpoint(conn, collection_id, stream_id)?;
    Ok(covered.is_some_and(|covered| space_seq <= covered))
}

pub(super) fn store_checkpoint(
    conn: &Connection,
    collection_id: &str,
    stream_id: Uuid,
    covers_through_seq: u64,
) -> Result<()> {
    conn.execute(
        r#"
        INSERT INTO stream_checkpoints (collection_id, stream_id, covers_through_seq)
        VALUES (?1, ?2, ?3)
        ON CONFLICT(collection_id, stream_id) DO UPDATE SET
            covers_through_seq = excluded.covers_through_seq
        "#,
        params![
            collection_id,
            stream_id.to_string(),
            i64::try_from(covers_through_seq).unwrap_or(i64::MAX)
        ],
    )?;
    Ok(())
}

/// The versions of a stream that the server confirmed no later than at `space_seq`.
pub(super) fn confirmed_versions(
    conn: &Connection,
    collection_id: &str,
    stream_id: Uuid,
    space_seq: u64,
) -> Result<Vec<Uuid>> {
    let mut statement = conn.prepare(
        "SELECT client_op_id FROM operation_states WHERE collection_id = ?1 AND stream_id = ?2 AND space_seq BETWEEN 1 AND ?3",
    )?;
    let ids = statement.query_map(
        params![
            collection_id,
            stream_id.to_string(),
            i64::try_from(space_seq).unwrap_or(i64::MAX)
        ],
        |row| uuid_column(0, &row.get::<_, String>(0)?),
    )?;
    Ok(ids.collect::<rusqlite::Result<_>>()?)
}

/// Changes the name that new conflict copies of an item are derived from.
pub(super) fn rename_item(
    conn: &Connection,
    collection_id: &str,
    stream_id: Uuid,
    logical_resource_id: &str,
) -> Result<()> {
    conn.execute(
        "UPDATE operation_states SET logical_resource_id = ?3 WHERE collection_id = ?1 AND stream_id = ?2",
        params![collection_id, stream_id.to_string(), logical_resource_id],
    )?;
    Ok(())
}

/// The names that the versions of a stream are stored under.
pub(super) fn stream_names(
    conn: &Connection,
    collection_id: &str,
    stream_id: Uuid,
) -> Result<HashSet<String>> {
    let mut statement = conn.prepare(
        "SELECT DISTINCT materialized_resource_id FROM operation_states WHERE collection_id = ?1 AND stream_id = ?2",
    )?;
    let names = statement.query_map(params![collection_id, stream_id.to_string()], |row| {
        row.get(0)
    })?;
    Ok(names.collect::<rusqlite::Result<_>>()?)
}

/// Rebuilds one stream's projection rows from its complete known version
/// graph. Arrival order cannot influence branch identity or which branch
/// inherits the canonical DAV resource name. The caller's transaction keeps the
/// rows and the graph they were built from together.
///
/// Every edit of a long stream comes through here, so contents are read only for
/// the branch heads and a row is written only when its value changes.
pub(super) fn reconcile_pim_stream(
    conn: &Connection,
    collection_id: &str,
    stream_id: Uuid,
    default_projection_resource_id: &str,
    kind: DavResourceKind,
) -> Result<()> {
    let versions = load_validated_pim_stream(
        conn,
        collection_id,
        stream_id,
        default_projection_resource_id,
    )?;
    let previous_projection_ids = versions
        .iter()
        .map(|(_, stored_name)| stored_name)
        .collect::<HashSet<_>>();
    let desired_projection_ids = versions
        .iter()
        .filter(|(assignment, _)| assignment.head)
        .map(|(assignment, _)| &assignment.projection_resource_id)
        .collect::<HashSet<_>>();
    let table = kind.table_name();
    for projection_id in previous_projection_ids.difference(&desired_projection_ids) {
        let deleted = conn.execute(
            &format!("DELETE FROM {table} WHERE collection_id = ?1 AND resource_id = ?2"),
            params![collection_id, projection_id],
        )?;
        conn.execute(
            "DELETE FROM resource_heads WHERE collection_id = ?1 AND resource_id = ?2",
            params![collection_id, projection_id],
        )?;
        if deleted > 0 {
            conn.execute(
                "INSERT INTO dav_changes (resource_kind, collection_id, resource_id, etag, deleted) VALUES (?1, ?2, ?3, NULL, 1)",
                params![kind.route_prefix(), collection_id, projection_id],
            )?;
        }
    }

    for (assignment, stored_name) in &versions {
        if assignment.projection_resource_id != *stored_name {
            conn.execute(
                "UPDATE operation_states SET materialized_resource_id = ?3 WHERE collection_id = ?1 AND client_op_id = ?2",
                params![
                    collection_id,
                    assignment.operation_id.to_string(),
                    assignment.projection_resource_id,
                ],
            )?;
        }
        if !assignment.head {
            continue;
        }
        store_resource_head(
            conn,
            collection_id,
            &assignment.projection_resource_id,
            assignment.operation_id,
        )?;
        let state = load_operation_state(conn, collection_id, assignment.operation_id)?
            .context("PIM branch head operation is missing")?;
        let Some(payload) = state.payload.as_deref().filter(|_| !state.deleted) else {
            let deleted = conn.execute(
                &format!("DELETE FROM {table} WHERE collection_id = ?1 AND resource_id = ?2"),
                params![collection_id, assignment.projection_resource_id],
            )?;
            if deleted > 0 {
                conn.execute(
                    "INSERT INTO dav_changes (resource_kind, collection_id, resource_id, etag, deleted) VALUES (?1, ?2, ?3, NULL, 1)",
                    params![kind.route_prefix(), collection_id, assignment.projection_resource_id],
                )?;
            }
            continue;
        };
        let payload_column = kind.payload_column();
        let etag = hex::encode(Sha256::digest(payload.as_bytes()));
        let existing: Option<(String, String)> = conn
            .query_row(
                &format!(
                    "SELECT {payload_column}, etag FROM {table} WHERE collection_id = ?1 AND resource_id = ?2"
                ),
                params![collection_id, assignment.projection_resource_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        if existing
            .as_ref()
            .is_some_and(|(existing_payload, existing_etag)| {
                existing_payload == payload && existing_etag == &etag
            })
        {
            continue;
        }
        conn.execute(
            &format!(
                "INSERT INTO {table} (collection_id, resource_id, {payload_column}, etag, updated_at_ms) VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(collection_id, resource_id) DO UPDATE SET
                   {payload_column} = excluded.{payload_column},
                   etag = excluded.etag,
                   updated_at_ms = excluded.updated_at_ms"
            ),
            params![
                collection_id,
                assignment.projection_resource_id,
                payload,
                etag,
                i64::try_from(state.space_seq).unwrap_or(i64::MAX),
            ],
        )?;
        conn.execute(
            "INSERT INTO dav_changes (resource_kind, collection_id, resource_id, etag, deleted) VALUES (?1, ?2, ?3, ?4, 0)",
            params![kind.route_prefix(), collection_id, assignment.projection_resource_id, etag],
        )?;
    }
    Ok(())
}

pub(super) fn delete_resource(
    conn: &Connection,
    kind: DavResourceKind,
    collection_id: &str,
    resource_id: &str,
) -> Result<bool> {
    let deleted = conn.execute(
        &format!(
            "DELETE FROM {} WHERE collection_id = ?1 AND resource_id = ?2",
            kind.table_name()
        ),
        params![collection_id, resource_id],
    )?;
    if deleted == 1 {
        conn.execute(
            "INSERT INTO dav_changes (resource_kind, collection_id, resource_id, etag, deleted) VALUES (?1, ?2, ?3, NULL, 1)",
            params![kind.route_prefix(), collection_id, resource_id],
        )?;
    }
    Ok(deleted == 1)
}

pub(super) fn queue_operation(
    conn: &Connection,
    envelope: &OperationEnvelopeV1,
    created_at_ms: i64,
) -> Result<()> {
    let encoded = rmp_serde::to_vec_named(envelope).context("encode operation outbox item")?;
    let queue_order: i64 = conn.query_row(
        "SELECT COALESCE(MAX(queue_order), 0) + 1 FROM operation_outbox",
        [],
        |row| row.get(0),
    )?;
    conn.execute(
        r#"
        INSERT INTO operation_outbox (
            space_id, client_op_id, envelope, created_at_ms, queue_order
        ) VALUES (?1, ?2, ?3, ?4, ?5)
        ON CONFLICT(space_id, client_op_id) DO UPDATE SET
            envelope = excluded.envelope,
            created_at_ms = excluded.created_at_ms
        "#,
        params![
            envelope.space_id.to_string(),
            envelope.client_op_id.to_string(),
            encoded,
            created_at_ms,
            queue_order
        ],
    )?;
    conn.execute(
        r#"
        INSERT INTO outbox_authors (space_id, client_op_id, author_device_id)
        VALUES (?1, ?2, ?3)
        ON CONFLICT(space_id, client_op_id) DO UPDATE SET
            author_device_id = excluded.author_device_id
        "#,
        params![
            envelope.space_id.to_string(),
            envelope.client_op_id.to_string(),
            envelope.author_device_id.to_string()
        ],
    )?;
    Ok(())
}

/// The version graph of one stream, without the contents of its versions.
pub(super) const PIM_GRAPH_SQL: &str = r#"
    SELECT client_op_id, parent_operation_id, seed_projection_resource_id,
           materialized_resource_id
    FROM operation_states
    WHERE collection_id = ?1 AND stream_id = ?2
"#;

/// Reads and validates the complete graph used to rebuild a stream. Every version
/// comes with the projection name that is stored for it now.
pub(super) fn load_validated_pim_stream(
    conn: &Connection,
    collection_id: &str,
    stream_id: Uuid,
    default_projection_resource_id: &str,
) -> Result<Vec<(PimBranchAssignmentV1, String)>> {
    let mut nodes = Vec::new();
    let mut stored_names = HashMap::new();
    let mut statement = conn.prepare(PIM_GRAPH_SQL)?;
    let mut rows = statement.query(params![collection_id, stream_id.to_string()])?;
    while let Some(row) = rows.next()? {
        let node = map_branch_node(row)?;
        stored_names.insert(node.operation_id, row.get(3)?);
        nodes.push(node);
    }
    assign_pim_branches(default_projection_resource_id, &nodes)?
        .into_iter()
        .map(|assignment| {
            let stored_name = stored_names
                .remove(&assignment.operation_id)
                .context("PIM branch assignment has no stored version")?;
            Ok((assignment, stored_name))
        })
        .collect()
}

pub(super) fn upsert_operation_state(
    conn: &Connection,
    state: &CachedOperationState,
) -> Result<()> {
    conn.execute(
        r#"
        INSERT INTO operation_states (
            client_op_id, collection_id, stream_id, logical_resource_id,
            materialized_resource_id, resource_kind, payload, deleted, space_seq,
            parent_operation_id, seed_projection_resource_id
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
        ON CONFLICT(collection_id, client_op_id) DO UPDATE SET
            stream_id = excluded.stream_id,
            logical_resource_id = excluded.logical_resource_id,
            materialized_resource_id = excluded.materialized_resource_id,
            resource_kind = excluded.resource_kind,
            payload = excluded.payload,
            deleted = excluded.deleted,
            parent_operation_id = excluded.parent_operation_id,
            seed_projection_resource_id = COALESCE(
                excluded.seed_projection_resource_id,
                operation_states.seed_projection_resource_id
            ),
            space_seq = MAX(operation_states.space_seq, excluded.space_seq)
        "#,
        params![
            state.client_op_id.to_string(),
            state.collection_id,
            state.stream_id.to_string(),
            state.logical_resource_id,
            state.materialized_resource_id,
            state.kind.route_prefix(),
            state.payload,
            i64::from(state.deleted),
            i64::try_from(state.space_seq).unwrap_or(i64::MAX),
            state.parent_operation_id.map(|value| value.to_string()),
            state.seed_projection_resource_id,
        ],
    )?;
    Ok(())
}

pub(super) fn uuid_column(column: usize, value: &str) -> rusqlite::Result<Uuid> {
    Uuid::parse_str(value).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(
            column,
            rusqlite::types::Type::Text,
            Box::new(error),
        )
    })
}

/// Reads the id, the parent and the snapshot name from the first three columns.
fn map_branch_node(row: &rusqlite::Row<'_>) -> rusqlite::Result<PimBranchNodeV1> {
    Ok(PimBranchNodeV1 {
        operation_id: uuid_column(0, &row.get::<_, String>(0)?)?,
        parent_operation_id: row
            .get::<_, Option<String>>(1)?
            .map(|value| uuid_column(1, &value))
            .transpose()?,
        seed_projection_resource_id: row.get(2)?,
    })
}

fn map_operation_state(row: &rusqlite::Row<'_>) -> rusqlite::Result<CachedOperationState> {
    let kind: String = row.get(5)?;
    let kind = match kind.as_str() {
        "carddav" => DavResourceKind::Contact,
        "caldav" => DavResourceKind::Calendar,
        "notes" => DavResourceKind::Note,
        _ => {
            return Err(rusqlite::Error::FromSqlConversionFailure(
                5,
                rusqlite::types::Type::Text,
                format!("unsupported cached resource kind {kind:?}").into(),
            ));
        }
    };
    Ok(CachedOperationState {
        client_op_id: uuid_column(0, &row.get::<_, String>(0)?)?,
        space_seq: u64::try_from(row.get::<_, i64>(8)?).unwrap_or(0),
        collection_id: row.get(1)?,
        stream_id: uuid_column(2, &row.get::<_, String>(2)?)?,
        logical_resource_id: row.get(3)?,
        materialized_resource_id: row.get(4)?,
        kind,
        payload: row.get(6)?,
        deleted: row.get::<_, i64>(7)? != 0,
        parent_operation_id: row
            .get::<_, Option<String>>(9)?
            .map(|value| uuid_column(9, &value))
            .transpose()?,
        seed_projection_resource_id: row.get(10)?,
    })
}

#[cfg(test)]
fn record_dav_change(conn: &Connection, resource: &LocalResource, deleted: bool) -> Result<()> {
    conn.execute(
        "INSERT INTO dav_changes (resource_kind, collection_id, resource_id, etag, deleted) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            resource.kind.route_prefix(),
            resource.collection_id,
            resource.resource_id,
            resource.etag,
            i64::from(deleted)
        ],
    )?;
    Ok(())
}

/// The account the cache is signed in with; empty where the cache has no attribution.
fn scope_account(conn: &Connection) -> Result<String> {
    Ok(conn
        .query_row(
            "SELECT account FROM refresh_credential_scope WHERE id = 1",
            [],
            |row| row.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten()
        .unwrap_or_default())
}

/// Whether the cache is signed in with an account, so that its rows have an owner.
pub(super) fn has_signed_in_account(conn: &Connection) -> Result<bool> {
    Ok(!scope_account(conn)?.is_empty())
}

pub(super) fn put_space(conn: &Connection, server: &str, space: &SpaceRecord) -> Result<()> {
    let account = scope_account(conn)?;
    conn.execute(
        "INSERT INTO remembered_spaces
            (server, account, space_id, name, key_epoch, cmk, sync_start_seq, read_only)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT(server, account, space_id) DO UPDATE SET
            name = excluded.name, key_epoch = excluded.key_epoch, cmk = excluded.cmk,
            sync_start_seq = excluded.sync_start_seq, read_only = excluded.read_only",
        params![
            server,
            account,
            space.space_id.to_string(),
            space.name,
            space.key_epoch,
            space.cmk.as_slice(),
            i64::try_from(space.sync_start_seq)?,
            space.read_only,
        ],
    )?;
    Ok(())
}

pub(super) fn delete_spaces(conn: &Connection, server: &str) -> Result<()> {
    let account = scope_account(conn)?;
    conn.execute(
        "DELETE FROM remembered_spaces WHERE server = ?1 AND account = ?2",
        params![server, account],
    )?;
    Ok(())
}

pub(super) fn replace_spaces(
    conn: &Connection,
    server: &str,
    spaces: &[SpaceRecord],
) -> Result<()> {
    delete_spaces(conn, server)?;
    for space in spaces {
        put_space(conn, server, space)?;
    }
    Ok(())
}

pub(super) fn list_spaces(conn: &Connection, server: &str) -> Result<Vec<SpaceRecord>> {
    let account = scope_account(conn)?;
    let mut statement = conn.prepare(
        "SELECT space_id, name, key_epoch, cmk, sync_start_seq, read_only
         FROM remembered_spaces WHERE server = ?1 AND account = ?2 ORDER BY name, space_id",
    )?;
    let rows = statement.query_map(params![server, account], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, u32>(2)?,
            row.get::<_, Vec<u8>>(3)?,
            row.get::<_, i64>(4)?,
            row.get::<_, bool>(5)?,
        ))
    })?;
    let mut spaces = Vec::new();
    for row in rows {
        let (space_id, name, key_epoch, cmk, sync_start_seq, read_only) = row?;
        let mut key = [0_u8; 32];
        anyhow::ensure!(
            cmk.len() == key.len(),
            "remembered space key has a wrong size"
        );
        key.copy_from_slice(&cmk);
        spaces.push(SpaceRecord {
            space_id: Uuid::parse_str(&space_id)?,
            name,
            key_epoch,
            cmk: key,
            sync_start_seq: u64::try_from(sync_start_seq)?,
            read_only,
        });
    }
    Ok(spaces)
}

#[cfg(feature = "local-bridge")]
pub(super) fn space_is_read_only(conn: &Connection, server: &str, space_id: Uuid) -> Result<bool> {
    let account = scope_account(conn)?;
    Ok(conn
        .query_row(
            "SELECT read_only FROM remembered_spaces
             WHERE server = ?1 AND account = ?2 AND space_id = ?3",
            params![server, account, space_id.to_string()],
            |row| row.get::<_, bool>(0),
        )
        .optional()?
        .unwrap_or(false))
}

pub(super) fn set_dav_enabled(conn: &Connection, server: &str, on: bool) -> Result<()> {
    let account = scope_account(conn)?;
    conn.execute(
        "INSERT INTO account_settings (server, account, dav_enabled) VALUES (?1, ?2, ?3)
         ON CONFLICT(server, account) DO UPDATE SET dav_enabled = excluded.dav_enabled",
        params![server, account, on],
    )?;
    Ok(())
}

pub(super) fn dav_enabled(conn: &Connection, server: &str) -> Result<bool> {
    let account = scope_account(conn)?;
    Ok(conn
        .query_row(
            "SELECT dav_enabled FROM account_settings WHERE server = ?1 AND account = ?2",
            params![server, account],
            |row| row.get::<_, bool>(0),
        )
        .optional()?
        .unwrap_or(false))
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;
    use crate::{
        local_bridge_runner::{DavResourceKind, LocalResource, UpsertOutcome, outbox},
        operation_envelope::{EnvelopeCipherSuite, EnvelopeKind},
    };
    use std::{
        sync::Arc,
        time::{SystemTime, UNIX_EPOCH},
    };

    fn temp_db_path(name: &str) -> PathBuf {
        let mut path = std::env::temp_dir();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        path.push(format!(
            "kamori_local_bridge_{name}_{}_{}.sqlite",
            std::process::id(),
            now
        ));
        path
    }

    #[test]
    fn legacy_refresh_scope_requires_exact_anchor_and_never_overwrites_endpoint() {
        for committed in [false, true] {
            let path = temp_db_path(if committed {
                "legacy-committed-scope"
            } else {
                "legacy-pending-scope"
            });
            let cache = LocalCache::new(path.clone(), Some(CacheKey::new([7; 32]))).unwrap();
            let attempt = cache.begin_refresh_rotation("T0").unwrap();
            if committed {
                cache.store_rotated_credentials("T0", "A1", "T1").unwrap();
            }
            assert!(
                cache
                    .bind_refresh_scope("https://other.example", "unrelated-account", Some("alice"))
                    .is_err()
            );
            cache
                .bind_refresh_scope("https://trusted.example", "T0", Some("alice"))
                .unwrap();
            cache
                .bind_refresh_scope("https://trusted.example", "T0", None)
                .unwrap();
            assert!(
                cache
                    .bind_refresh_scope("https://trusted.example", "T0", Some("bob"))
                    .is_err()
            );
            assert!(
                cache
                    .bind_refresh_scope("https://other.example", "T0", Some("alice"))
                    .is_err()
            );
            cache
                .bind_refresh_scope("https://trusted.example", "T0", Some("alice"))
                .unwrap();

            if committed {
                assert_eq!(
                    cache.recover_rotated_credentials(Some("T0")).unwrap(),
                    Some(("A1".into(), "T1".into()))
                );
            } else {
                assert_eq!(cache.begin_refresh_rotation("T0").unwrap(), attempt);
            }
            drop(cache);
            let _ = std::fs::remove_file(path);
        }
    }

    #[test]
    fn fresh_session_replaces_credentials_atomically_and_preserves_pim_and_cursors() {
        let path = temp_db_path("fresh-session");
        let cache = LocalCache::new(path.clone(), Some(CacheKey::new([7; 32]))).unwrap();
        let resource = LocalResource {
            collection_id: "personal".into(),
            resource_id: "alice.vcf".into(),
            kind: DavResourceKind::Contact,
            payload: "BEGIN:VCARD".into(),
            etag: "etag1".into(),
            updated_at_ms: 1000,
        };
        cache.upsert_lww(&resource).unwrap();
        cache.advance_last_seq("space:personal", 23).unwrap();
        cache
            .start_refresh_session("https://old.example", "alice", "A0", "T0")
            .unwrap();
        let old_attempt = cache.begin_refresh_rotation("T0").unwrap();
        cache
            .start_refresh_session("https://new.example", "bob", "B0", "U0")
            .unwrap();
        assert!(
            cache
                .recover_rotated_credentials(Some("T0"))
                .unwrap()
                .is_none()
        );
        assert_eq!(
            cache.recover_rotated_credentials(Some("U0")).unwrap(),
            Some(("B0".into(), "U0".into()))
        );
        assert_ne!(cache.begin_refresh_rotation("U0").unwrap(), old_attempt);
        assert_eq!(
            cache
                .get_resource(DavResourceKind::Contact, "personal", "alice.vcf")
                .unwrap()
                .unwrap()
                .payload,
            resource.payload
        );
        assert_eq!(cache.load_last_seq("space:personal").unwrap(), 23);
        assert!(
            cache
                .bind_refresh_scope("https://old.example", "T0", Some("alice"))
                .is_err()
        );
        cache
            .bind_refresh_scope("https://new.example", "U0", Some("bob"))
            .unwrap();
        drop(cache);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn unattributed_frb_runtime_keeps_existing_fresh_login_and_endpoint_switch_behavior() {
        let path = temp_db_path("frb-unattributed-scope");
        let cache = LocalCache::new(path.clone(), Some(CacheKey::new([7; 32]))).unwrap();
        cache.store_rotated_credentials("T0", "A1", "T1").unwrap();
        cache
            .bind_refresh_scope("https://first.example", "T0", None)
            .unwrap();
        assert_eq!(
            cache
                .recover_rotated_credentials(Some("T0"))
                .unwrap()
                .unwrap()
                .1,
            "T1"
        );
        cache
            .bind_refresh_scope("https://second.example", "new-independent-signin", None)
            .unwrap();
        assert!(
            cache
                .recover_rotated_credentials(Some("new-independent-signin"))
                .unwrap()
                .is_none()
        );
        // A desktop establishes attribution explicitly; subsequent runner opens
        // enforce the same endpoint, account and generation without weakening it.
        cache
            .bind_refresh_scope("https://first.example", "T0", Some("alice"))
            .unwrap();
        assert!(
            cache
                .bind_refresh_scope("https://second.example", "T0", None)
                .is_err()
        );
        drop(cache);
        let _ = std::fs::remove_file(path);
    }

    fn test_envelope(space_id: Uuid, client_op_id: Uuid) -> OperationEnvelopeV1 {
        OperationEnvelopeV1 {
            space_id,
            stream_id: Uuid::new_v4(),
            client_op_id,
            author_device_id: Uuid::new_v4(),
            key_epoch: 1,
            envelope_kind: EnvelopeKind::Operation,
            cipher_suite: EnvelopeCipherSuite::Xchacha20Poly1305,
            nonce: vec![1; 24],
            ciphertext: vec![2; 16],
            signature: vec![3; 64],
        }
    }

    #[test]
    fn lww_prefers_newer_payload() {
        let db_path = temp_db_path("lww_prefers_newer_payload");
        let cache = LocalCache::new(db_path.clone(), None).expect("cache");

        let base = LocalResource {
            kind: DavResourceKind::Contact,
            collection_id: "personal".to_string(),
            resource_id: "alice.vcf".to_string(),
            payload: "VERSION:4.0".to_string(),
            etag: "etag1".to_string(),
            updated_at_ms: 1000,
        };
        let newer = LocalResource {
            payload: "VERSION:4.0\nFN:Alice".to_string(),
            etag: "etag2".to_string(),
            updated_at_ms: 2000,
            ..base.clone()
        };
        let stale = LocalResource {
            payload: "STALE".to_string(),
            etag: "etag3".to_string(),
            updated_at_ms: 1500,
            ..base.clone()
        };

        let first = cache.upsert_lww(&base).expect("insert");
        let second = cache.upsert_lww(&newer).expect("update");
        let third = cache.upsert_lww(&stale).expect("stale");

        assert_eq!(first, UpsertOutcome::Inserted);
        assert_eq!(second, UpsertOutcome::Updated);
        assert_eq!(third, UpsertOutcome::IgnoredStale);

        let saved = cache
            .get_resource(DavResourceKind::Contact, "personal", "alice.vcf")
            .expect("query")
            .expect("resource exists");
        assert_eq!(saved.payload, newer.payload);

        let _ = std::fs::remove_file(db_path);
    }

    #[test]
    fn rotated_credentials_recover_only_from_the_current_or_previous_token() {
        let db_path = temp_db_path("rotated_credentials");
        let cache = LocalCache::new(db_path.clone(), Some(CacheKey::new([9; 32])))
            .expect("encrypted cache");
        cache
            .store_rotated_credentials("refresh-old", "access-new", "refresh-new")
            .expect("store rotation");
        for supplied in ["refresh-old", "refresh-new"] {
            assert_eq!(
                cache
                    .recover_rotated_credentials(Some(supplied))
                    .expect("recover credentials"),
                Some(("access-new".to_string(), "refresh-new".to_string()))
            );
        }
        assert_eq!(
            cache
                .recover_rotated_credentials(Some("unrelated-account-token"))
                .expect("reject unrelated token"),
            None
        );
        cache
            .clear_runtime_credentials()
            .expect("clear credentials");
        assert_eq!(
            cache
                .recover_rotated_credentials(Some("refresh-new"))
                .expect("credentials stay cleared"),
            None
        );
        let _ = std::fs::remove_file(db_path);
    }

    #[test]
    fn refresh_rotation_attempt_is_random_stable_and_token_scoped() {
        let db_path = temp_db_path("refresh_rotation_attempt");
        let cache = LocalCache::new(db_path.clone(), Some(CacheKey::new([9; 32])))
            .expect("encrypted cache");
        let first = cache
            .begin_refresh_rotation("refresh-old")
            .expect("begin rotation");
        assert_eq!(
            cache
                .begin_refresh_rotation("refresh-old")
                .expect("resume rotation"),
            first
        );
        let second = cache
            .begin_refresh_rotation("refresh-other")
            .expect("begin other rotation");
        assert_ne!(second, first);
        cache
            .store_rotated_credentials("refresh-other", "access-new", "refresh-new")
            .expect("commit rotation");
        let third = cache
            .begin_refresh_rotation("refresh-new")
            .expect("begin next generation");
        assert_ne!(third, second);
        let _ = std::fs::remove_file(db_path);
    }

    fn assert_unreadable(error: &anyhow::Error) {
        assert!(
            matches!(error.downcast_ref(), Some(CacheOpenError::Unreadable)),
            "expected Unreadable as the root error, got {error:#}"
        );
        // FRB prints only the outermost layer, so the marker must be in it.
        assert!(error.to_string().starts_with("cache_unreadable:"));
    }

    fn sidecars(path: &std::path::Path) -> Vec<PathBuf> {
        ["-wal", "-shm", "-journal", ".plain-backup"]
            .iter()
            .map(|suffix| PathBuf::from(format!("{}{suffix}", path.display())))
            .collect()
    }

    #[test]
    fn wrong_key_is_reported_and_leaves_the_file_unchanged() {
        let db_path = temp_db_path("wrong_key");
        drop(
            LocalCache::new(db_path.clone(), Some(CacheKey::new([1; 32])))
                .expect("encrypted cache"),
        );
        let before = std::fs::read(&db_path).unwrap();
        let error = LocalCache::new(db_path.clone(), Some(CacheKey::new([2; 32])))
            .err()
            .expect("wrong key must fail");
        assert_unreadable(&error);
        assert_eq!(std::fs::read(&db_path).unwrap(), before);
        assert!(sidecars(&db_path).iter().all(|file| !file.exists()));
        let _ = std::fs::remove_file(db_path);
    }

    #[test]
    fn encrypted_cache_without_a_key_is_reported_and_left_unchanged() {
        let db_path = temp_db_path("missing_key");
        drop(
            LocalCache::new(db_path.clone(), Some(CacheKey::new([1; 32])))
                .expect("encrypted cache"),
        );
        let before = std::fs::read(&db_path).unwrap();
        let error = LocalCache::new(db_path.clone(), None)
            .err()
            .expect("missing key must fail");
        assert_unreadable(&error);
        assert_eq!(std::fs::read(&db_path).unwrap(), before);
        let _ = std::fs::remove_file(db_path);
    }

    #[test]
    fn plaintext_cache_is_rejected_without_creating_a_backup_copy() {
        let db_path = temp_db_path("plaintext_rejected");
        drop(LocalCache::new(db_path.clone(), None).expect("plaintext cache"));
        let before = std::fs::read(&db_path).unwrap();
        let error = LocalCache::new(db_path.clone(), Some(CacheKey::new([9; 32])))
            .err()
            .expect("plaintext cache must fail closed");
        assert_unreadable(&error);
        assert_eq!(std::fs::read(&db_path).unwrap(), before);
        assert!(sidecars(&db_path).iter().all(|file| !file.exists()));
        let _ = std::fs::remove_file(db_path);
    }

    /// Builds what a killed process leaves behind: a main file plus a `-wal`
    /// holding committed rows that were never checkpointed.
    fn cache_with_leftover_wal(name: &str, key: [u8; 32], with_shm: bool) -> PathBuf {
        let key = CacheKey::new(key);
        let live = temp_db_path(name);
        let cache = LocalCache::new(live.clone(), Some(key)).expect("encrypted cache");
        drop(cache);
        let conn = open_keyed(&live, Some(&key)).unwrap();
        conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0;")
            .unwrap();
        conn.execute(
            "INSERT INTO contacts VALUES ('personal', 'wal.vcf', 'BEGIN:VCARD', 'e', 1)",
            [],
        )
        .unwrap();
        let copy = temp_db_path(&format!("{name}_copy"));
        std::fs::copy(&live, &copy).unwrap();
        std::fs::copy(
            format!("{}-wal", live.display()),
            format!("{}-wal", copy.display()),
        )
        .unwrap();
        if with_shm {
            std::fs::copy(
                format!("{}-shm", live.display()),
                format!("{}-shm", copy.display()),
            )
            .unwrap();
        }
        drop(conn);
        for file in std::iter::once(live.clone()).chain(sidecars(&live)) {
            let _ = std::fs::remove_file(file);
        }
        copy
    }

    #[test]
    fn rejected_key_leaves_main_file_and_wal_unchanged() {
        for (with_shm, supplied) in [
            (false, Some(CacheKey::new([2; 32]))),
            (true, Some(CacheKey::new([2; 32]))),
            (false, None),
        ] {
            let path = cache_with_leftover_wal("leftover_wal", [1; 32], with_shm);
            let wal = PathBuf::from(format!("{}-wal", path.display()));
            let main_before = std::fs::read(&path).unwrap();
            let wal_before = std::fs::read(&wal).unwrap();
            assert!(!wal_before.is_empty());

            let error = LocalCache::new(path.clone(), supplied)
                .err()
                .expect("rejected key must fail");
            assert_unreadable(&error);
            assert_eq!(std::fs::read(&path).unwrap(), main_before);
            assert_eq!(std::fs::read(&wal).unwrap(), wal_before);

            // The rows that only lived in the WAL are still there for the right key.
            let cache =
                LocalCache::new(path.clone(), Some(CacheKey::new([1; 32]))).expect("right key");
            assert!(
                cache
                    .get_resource(DavResourceKind::Contact, "personal", "wal.vcf")
                    .unwrap()
                    .is_some()
            );
            drop(cache);
            for file in std::iter::once(path.clone()).chain(sidecars(&path)) {
                let _ = std::fs::remove_file(file);
            }
        }
    }

    #[test]
    fn other_open_failures_are_not_reported_as_unreadable() {
        let db_path = temp_db_path("missing_folder")
            .join("nested")
            .join("cache.sqlite3");
        let error = LocalCache::new(db_path, Some(CacheKey::new([9; 32])))
            .err()
            .expect("missing folder must fail");
        assert!(error.downcast_ref::<CacheOpenError>().is_none());
        assert!(!format!("{error:#}").contains("cache_unreadable"));
    }

    fn remove_cache(path: &Path) {
        for file in std::iter::once(path.to_path_buf()).chain(sidecars(path)) {
            let _ = std::fs::remove_file(file);
        }
    }

    #[test]
    fn same_file_shares_one_connection() {
        let folder = std::env::temp_dir().join(format!("kamori-shared-{}", Uuid::new_v4()));
        std::fs::create_dir_all(folder.join("nested")).unwrap();
        let first = LocalCache::new(folder.join("cache.sqlite"), Some(CacheKey::new([1; 32])))
            .expect("open");
        // `Path` already ignores an inner `.`, so `..` is what proves that the
        // folder is resolved and not only compared.
        for spelling in ["./cache.sqlite", "nested/../cache.sqlite"] {
            let second = LocalCache::new(folder.join(spelling), Some(CacheKey::new([1; 32])))
                .expect("open again");
            assert!(Arc::ptr_eq(first.shared(), second.shared()), "{spelling}");
        }
        let other = LocalCache::new(folder.join("other.sqlite"), Some(CacheKey::new([1; 32])))
            .expect("other");
        assert!(!Arc::ptr_eq(first.shared(), other.shared()));
        drop((first, other));
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn failed_write_is_rolled_back() {
        let db_path = temp_db_path("failed_write");
        let cache = LocalCache::new(db_path.clone(), Some(CacheKey::new([1; 32]))).expect("cache");
        let insert = "INSERT INTO sync_cursors (scope, last_seq_id) VALUES ('space:one', 5)";
        let error = cache
            .write(|tx| {
                tx.execute(insert, [])?;
                Err::<(), _>(anyhow::anyhow!("interrupted"))
            })
            .unwrap_err();
        assert_eq!(error.to_string(), "interrupted");
        assert_eq!(cache.load_last_seq("space:one").unwrap(), 0);

        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            cache.write(|tx| -> Result<()> {
                tx.execute(insert, [])?;
                panic!("synthetic panic inside a write");
            })
        }));
        assert!(panicked.is_err());
        assert_eq!(cache.load_last_seq("space:one").unwrap(), 0);
        cache.advance_last_seq("space:one", 7).unwrap();
        assert_eq!(cache.load_last_seq("space:one").unwrap(), 7);
        drop(cache);
        remove_cache(&db_path);
    }

    #[test]
    fn sqlite_errors_stay_downcastable() {
        let db_path = temp_db_path("downcast");
        let cache = LocalCache::new(db_path.clone(), None).expect("cache");
        let sql = "INSERT INTO missing_table VALUES (1)";
        let written = cache.write(|tx| Ok(tx.execute(sql, [])?)).unwrap_err();
        assert!(written.downcast_ref::<rusqlite::Error>().is_some());
        let read = cache
            .read(|conn| Ok(conn.prepare(sql).map(drop)?))
            .unwrap_err();
        assert!(read.downcast_ref::<rusqlite::Error>().is_some());
        drop(cache);
        remove_cache(&db_path);
    }

    #[test]
    fn writes_survive_power_loss_settings() {
        let db_path = temp_db_path("power_loss");
        let cache = LocalCache::new(db_path.clone(), Some(CacheKey::new([1; 32]))).expect("cache");
        for (pragma, expected) in [("synchronous", 2), ("fullfsync", 1), ("busy_timeout", 5000)] {
            let value: i64 = cache
                .read(|conn| Ok(conn.pragma_query_value(None, pragma, |row| row.get(0))?))
                .unwrap();
            assert_eq!(value, expected, "{pragma}");
        }
        drop(cache);
        remove_cache(&db_path);
    }

    #[test]
    fn rejected_first_open_does_not_block_the_right_key() {
        let db_path = temp_db_path("rejected_first_open");
        drop(LocalCache::new(db_path.clone(), Some(CacheKey::new([1; 32]))).expect("create"));
        assert!(LocalCache::new(db_path.clone(), Some(CacheKey::new([2; 32]))).is_err());
        let cache =
            LocalCache::new(db_path.clone(), Some(CacheKey::new([1; 32]))).expect("right key");
        drop(cache);
        // The last owner closed the connection, which removes the WAL files.
        assert!(sidecars(&db_path).iter().all(|file| !file.exists()));
        remove_cache(&db_path);
    }

    #[test]
    fn open_racing_with_the_last_close_succeeds() {
        let db_path = temp_db_path("open_close_race");
        std::thread::scope(|threads| {
            for owner in 0..4 {
                let db_path = &db_path;
                threads.spawn(move || {
                    for seq in 1..=50 {
                        let cache = LocalCache::new(db_path.clone(), Some(CacheKey::new([1; 32])))
                            .expect("open");
                        let scope = format!("space:{owner}");
                        assert_eq!(cache.load_last_seq(&scope).unwrap(), seq - 1);
                        cache.advance_last_seq(&scope, seq).expect("store cursor");
                    }
                });
            }
        });
        remove_cache(&db_path);
    }

    #[test]
    fn open_file_rejects_another_key() {
        let db_path = temp_db_path("open_other_key");
        let cache = LocalCache::new(db_path.clone(), Some(CacheKey::new([1; 32])))
            .expect("encrypted cache");
        cache.advance_last_seq("space:one", 1).unwrap();
        for other in [Some(CacheKey::new([2; 32])), None] {
            let error = LocalCache::new(db_path.clone(), other)
                .err()
                .expect("another key must fail");
            assert_unreadable(&error);
            assert_eq!(cache.load_last_seq("space:one").unwrap(), 1);
        }
        cache.advance_last_seq("space:one", 2).unwrap();
        assert_eq!(cache.load_last_seq("space:one").unwrap(), 2);
        drop(cache);
        remove_cache(&db_path);
    }

    /// `reset_unreadable_cache` relies on this: while it holds the registry lock, no
    /// live entry must mean that the file is closed, not that it is being closed.
    #[test]
    fn last_handle_closes_under_the_registry_lock() {
        let db_path = temp_db_path("close_under_lock");
        let cache = LocalCache::new(db_path.clone(), Some(CacheKey::new([1; 32]))).expect("cache");
        cache.advance_last_seq("space:one", 1).unwrap();
        let wal = PathBuf::from(format!("{}-wal", db_path.display()));
        assert!(wal.exists());

        let entry = registry_path(&db_path).unwrap();
        let caches = open_caches();
        let closer = std::thread::spawn(move || drop(cache));
        let deadline = std::time::Instant::now() + Duration::from_millis(200);
        while std::time::Instant::now() < deadline {
            // Only the count is read: an upgraded handle could become the last one.
            assert_eq!(caches[&entry].strong_count(), 1, "closed without the lock");
            assert!(wal.exists());
            std::thread::sleep(Duration::from_millis(5));
        }
        drop(caches);
        closer.join().unwrap();
        assert!(!open_caches().contains_key(&entry));
        assert!(
            !wal.exists(),
            "the close is complete when the entry is gone"
        );
        remove_cache(&db_path);
    }

    #[test]
    fn reset_sets_an_unreadable_cache_aside() {
        let path = cache_with_leftover_wal("reset_unreadable", [1; 32], true);
        let [wal, shm] = ["-wal", "-shm"].map(|end| format!("{}{end}", path.display()));
        assert!(Path::new(&wal).exists() && Path::new(&shm).exists());

        let aside = reset_unreadable_cache(&path, Some(CacheKey::new([2; 32]))).expect("reset");
        for file in [path.as_path(), Path::new(&wal), Path::new(&shm)] {
            assert!(!file.exists(), "{} is still there", file.display());
        }
        for file in [&wal, &shm] {
            assert!(Path::new(&format!("{file}{}", aside.suffix)).exists());
        }

        let cache = LocalCache::new(path.clone(), Some(CacheKey::new([2; 32]))).expect("new cache");
        assert!(
            cache
                .get_resource(DavResourceKind::Contact, "personal", "wal.vcf")
                .unwrap()
                .is_none()
        );
        drop(cache);
        remove_cache(&path);
    }

    /// The file at `path` plus its sidecars, under `suffix`.
    fn aside_name(path: &Path, extra: &str, suffix: &str) -> PathBuf {
        PathBuf::from(format!("{}{extra}{suffix}", path.display()))
    }

    #[test]
    fn reset_without_a_key_sets_the_cache_aside() {
        let path = cache_with_leftover_wal("reset_no_key", [1; 32], true);
        let main = std::fs::read(&path).unwrap();
        let wal = std::fs::read(format!("{}-wal", path.display())).unwrap();

        let aside = reset_unreadable_cache(&path, None).expect("reset");
        assert!(aside.suffix.starts_with(".unreadable-"));
        assert!(aside.suffix[".unreadable-".len()..].parse::<u64>().is_ok());
        for extra in ["", "-wal", "-shm"] {
            assert!(!aside_name(&path, extra, "").exists(), "{extra}");
        }
        assert_eq!(
            std::fs::read(aside_name(&path, "", &aside.suffix)).unwrap(),
            main
        );
        assert_eq!(
            std::fs::read(aside_name(&path, "-wal", &aside.suffix)).unwrap(),
            wal
        );
        assert!(aside_name(&path, "-shm", &aside.suffix).exists());

        // The next open starts over.
        drop(LocalCache::new(path.clone(), Some(CacheKey::new([9; 32]))).expect("new cache"));
        remove_cache(&path);
        for extra in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(aside_name(&path, extra, &aside.suffix));
        }
    }

    #[test]
    fn reset_without_a_key_refuses_an_open_cache() {
        let db_path = temp_db_path("reset_no_key_open");
        let cache = LocalCache::new(db_path.clone(), Some(CacheKey::new([1; 32]))).expect("cache");
        cache.advance_last_seq("space:one", 7).unwrap();

        let error = reset_unreadable_cache(&db_path, None).expect_err("open file");
        assert!(!format!("{error:#}").contains("cache_unreadable"));
        assert!(db_path.exists());
        assert_eq!(cache.load_last_seq("space:one").unwrap(), 7);
        drop(cache);
        remove_cache(&db_path);
    }

    #[test]
    fn reset_with_a_key_refuses_a_readable_cache() {
        let path = cache_with_leftover_wal("reset_key_readable", [1; 32], false);
        let error =
            reset_unreadable_cache(&path, Some(CacheKey::new([1; 32]))).expect_err("readable");
        assert!(!format!("{error:#}").contains("cache_unreadable"));
        assert!(path.exists());
        let cache =
            LocalCache::new(path.clone(), Some(CacheKey::new([1; 32]))).expect("still opens");
        assert!(
            cache
                .get_resource(DavResourceKind::Contact, "personal", "wal.vcf")
                .unwrap()
                .is_some()
        );
        drop(cache);
        remove_cache(&path);
    }

    #[test]
    fn reset_refuses_a_cache_that_cannot_be_read_from_disk() {
        let path = cache_with_leftover_wal("reset_eio", [1; 32], true);
        let files: Vec<_> = ["", "-wal", "-shm"]
            .iter()
            .map(|extra| std::fs::read(aside_name(&path, extra, "")).unwrap())
            .collect();
        TEST_OPEN_CALLS.set(0);
        TEST_OPEN_HOOK.with_borrow_mut(|hook| {
            *hook = Some(Box::new(|_| {
                Some(std::io::Error::from_raw_os_error(5).into())
            }));
        });
        let error =
            reset_unreadable_cache(&path, Some(CacheKey::new([2; 32]))).expect_err("I/O error");
        TEST_OPEN_HOOK.with_borrow_mut(|hook| *hook = None);
        assert!(
            error.downcast_ref::<CacheOpenError>().is_none(),
            "{error:#}"
        );
        assert!(!format!("{error:#}").contains("cache_unreadable"));
        for (extra, bytes) in ["", "-wal", "-shm"].iter().zip(files) {
            assert_eq!(std::fs::read(aside_name(&path, extra, "")).unwrap(), bytes);
        }
        remove_cache(&path);
    }

    #[test]
    fn reset_without_a_key_refuses_a_wal_that_cannot_be_read() {
        let path = temp_db_path("reset_no_key_wal_eio");
        drop(LocalCache::new(path.clone(), Some(CacheKey::new([1; 32]))).expect("cache"));
        // A folder in place of the log cannot be read as a file.
        let wal = aside_name(&path, "-wal", "");
        std::fs::create_dir(&wal).unwrap();
        let before = std::fs::read(&path).unwrap();

        let error = reset_unreadable_cache(&path, None).expect_err("unreadable log");
        assert!(!format!("{error:#}").contains("cache_unreadable"));
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert!(wal.is_dir());
        std::fs::remove_dir(&wal).unwrap();
        remove_cache(&path);
    }

    #[test]
    fn reset_opens_the_cache_twice_before_setting_it_aside() {
        let path = cache_with_leftover_wal("reset_twice", [1; 32], false);
        let readable = {
            let copy = temp_db_path("reset_twice_readable");
            drop(LocalCache::new(copy.clone(), Some(CacheKey::new([2; 32]))).expect("readable"));
            copy
        };
        let target = path.clone();
        let source = readable.clone();
        TEST_OPEN_CALLS.set(0);
        TEST_OPEN_HOOK.with_borrow_mut(|hook| {
            *hook = Some(Box::new(move |call| {
                // The second look finds a file that opens.
                if call == 1 {
                    std::fs::copy(&source, &target).unwrap();
                    let _ = std::fs::remove_file(aside_name(&target, "-wal", ""));
                }
                None
            }));
        });
        let error =
            reset_unreadable_cache(&path, Some(CacheKey::new([2; 32]))).expect_err("second open");
        TEST_OPEN_HOOK.with_borrow_mut(|hook| *hook = None);
        assert!(error.to_string().contains("can be opened"), "{error:#}");
        assert!(path.exists());
        drop(LocalCache::new(path.clone(), Some(CacheKey::new([2; 32]))).expect("still opens"));
        remove_cache(&path);
        remove_cache(&readable);
    }

    #[test]
    fn reset_refuses_a_readable_cache() {
        let assert_refused = |path: &Path| {
            let error =
                reset_unreadable_cache(path, Some(CacheKey::new([1; 32]))).expect_err("readable");
            assert!(!format!("{error:#}").contains("cache_unreadable"));
        };
        // The contact lives only in the leftover WAL, as after a killed process.
        let path = cache_with_leftover_wal("reset_readable", [1; 32], false);
        assert_refused(&path);

        let unsent = test_envelope(Uuid::new_v4(), Uuid::new_v4());
        let cache =
            LocalCache::new(path.clone(), Some(CacheKey::new([1; 32]))).expect("still opens");
        cache.write(|tx| queue_operation(tx, &unsent, 1)).unwrap();
        drop(cache);
        assert_refused(&path);

        let cache =
            LocalCache::new(path.clone(), Some(CacheKey::new([1; 32]))).expect("still opens");
        assert!(
            cache
                .get_resource(DavResourceKind::Contact, "personal", "wal.vcf")
                .unwrap()
                .is_some()
        );
        let queued = cache.list_queued_operations().unwrap();
        assert_eq!(queued.len(), 1);
        assert_eq!(queued[0].client_op_id, unsent.client_op_id);
        drop(cache);
        remove_cache(&path);
    }

    /// The wrong key alone would call this file unreadable, although its owner is
    /// still writing to it.
    #[test]
    fn reset_refuses_a_cache_that_is_open() {
        let db_path = temp_db_path("reset_open");
        let cache = LocalCache::new(db_path.clone(), Some(CacheKey::new([1; 32]))).expect("cache");
        cache.advance_last_seq("space:one", 7).unwrap();

        let error =
            reset_unreadable_cache(&db_path, Some(CacheKey::new([2; 32]))).expect_err("open file");
        assert!(!format!("{error:#}").contains("cache_unreadable"));
        assert!(db_path.exists());

        drop(cache);
        let cache =
            LocalCache::new(db_path.clone(), Some(CacheKey::new([1; 32]))).expect("still opens");
        assert_eq!(cache.load_last_seq("space:one").unwrap(), 7);
        drop(cache);
        remove_cache(&db_path);
    }

    #[test]
    fn reset_refuses_when_the_key_could_not_be_checked() {
        // A folder in place of the file fails to open for a reason other than the key.
        let path = temp_db_path("reset_other_error");
        std::fs::create_dir(&path).unwrap();
        let wal = PathBuf::from(format!("{}-wal", path.display()));
        std::fs::write(&wal, b"leftover").unwrap();

        let error = reset_unreadable_cache(&path, Some(CacheKey::new([1; 32])))
            .expect_err("cannot be opened");
        assert!(error.downcast_ref::<CacheOpenError>().is_none());
        assert!(path.exists());
        assert_eq!(std::fs::read(&wal).unwrap(), b"leftover");
        std::fs::remove_dir(&path).unwrap();
        std::fs::remove_file(&wal).unwrap();
    }

    #[test]
    fn reset_refuses_a_busy_cache() {
        // The reset keeps every other cache from being opened while it waits.
        TEST_BUSY_TIMEOUT.set(Duration::from_millis(50));
        let db_path = temp_db_path("reset_busy");
        // Not opened through the registry, like a connection of another process.
        let other = open_keyed(&db_path, Some(&CacheKey::new([1; 32]))).unwrap();
        other
            .execute_batch("CREATE TABLE probe (id INTEGER); BEGIN EXCLUSIVE;")
            .unwrap();
        let error =
            reset_unreadable_cache(&db_path, Some(CacheKey::new([2; 32]))).expect_err("busy file");
        let code = error
            .downcast_ref::<rusqlite::Error>()
            .and_then(rusqlite::Error::sqlite_error_code);
        assert_eq!(code, Some(rusqlite::ErrorCode::DatabaseBusy), "{error:#}");
        assert!(db_path.exists());
        drop(other);
        remove_cache(&db_path);
    }

    /// SQLCipher's default, which the cache does not change.
    const PAGE_SIZE: usize = 4096;
    /// Queries that name a page of a new cache, by when an open needs that page.
    const READ_WITH_THE_SCHEMA: &str =
        "SELECT max(pageno) FROM dbstat WHERE name = 'sqlite_schema' AND pagetype = 'leaf'";
    const READ_BY_THE_SCHEMA_SETUP: &str =
        "SELECT rootpage FROM sqlite_master WHERE name = 'sync_cursors'";

    /// Flips one byte inside a page. The page number comes from a cache of its own,
    /// because opening `path` to ask would already merge its WAL.
    fn damage_page(path: &Path, page_query: &str) {
        let reference = temp_db_path("page_numbers");
        let cache =
            LocalCache::new(reference.clone(), Some(CacheKey::new([1; 32]))).expect("reference");
        let page: u32 = cache
            .read(|conn| Ok(conn.query_row(page_query, [], |row| row.get(0))?))
            .unwrap();
        drop(cache);
        remove_cache(&reference);
        let mut bytes = std::fs::read(path).unwrap();
        bytes[(page as usize - 1) * PAGE_SIZE + PAGE_SIZE / 2] ^= 0xff;
        std::fs::write(path, bytes).unwrap();
    }

    fn assert_reset_starts_over(path: &Path) {
        reset_unreadable_cache(path, Some(CacheKey::new([1; 32]))).expect("reset");
        assert!(!path.exists());
        assert!(sidecars(path).iter().all(|file| !file.exists()));
        let cache =
            LocalCache::new(path.to_path_buf(), Some(CacheKey::new([1; 32]))).expect("new cache");
        assert!(
            cache
                .list_resources(DavResourceKind::Contact, "personal")
                .unwrap()
                .is_empty()
        );
        drop(cache);
        remove_cache(path);
    }

    #[test]
    fn damaged_cache_is_unreadable_unchanged_and_can_be_reset() {
        type Damage = fn(&Path);
        let damages: [(&str, Damage); 3] = [
            ("first page", |path| damage_page(path, "SELECT 1")),
            ("schema page", |path| {
                damage_page(path, READ_WITH_THE_SCHEMA)
            }),
            ("truncated", |path| {
                let bytes = std::fs::read(path).unwrap();
                std::fs::write(path, &bytes[..PAGE_SIZE]).unwrap();
            }),
        ];
        for (name, damage) in damages {
            let path = cache_with_leftover_wal("damaged", [1; 32], false);
            let wal = PathBuf::from(format!("{}-wal", path.display()));
            damage(&path);
            let main_before = std::fs::read(&path).unwrap();
            let wal_before = std::fs::read(&wal).unwrap();

            let error = LocalCache::new(path.clone(), Some(CacheKey::new([1; 32])))
                .err()
                .unwrap_or_else(|| panic!("{name}: a damaged file must fail"));
            assert_unreadable(&error);
            assert_eq!(std::fs::read(&path).unwrap(), main_before, "{name}");
            assert_eq!(std::fs::read(&wal).unwrap(), wal_before, "{name}");
            assert_reset_starts_over(&path);
        }
    }

    #[test]
    fn damage_found_by_the_schema_setup_is_unreadable_and_can_be_reset() {
        let path = temp_db_path("damaged_setup");
        let cache = LocalCache::new(path.clone(), Some(CacheKey::new([1; 32]))).expect("cache");
        // Gives the setup something to write before it meets the damaged page.
        cache
            .write(|tx| Ok(tx.execute_batch("DROP TABLE refresh_rotation_attempt")?))
            .unwrap();
        drop(cache);
        damage_page(&path, READ_BY_THE_SCHEMA_SETUP);
        let before = std::fs::read(&path).unwrap();

        let error = LocalCache::new(path.clone(), Some(CacheKey::new([1; 32])))
            .err()
            .expect("a damaged file must fail");
        assert_unreadable(&error);
        assert_eq!(std::fs::read(&path).unwrap(), before, "not rolled back");
        assert_reset_starts_over(&path);
    }

    #[test]
    fn reset_refuses_a_busy_damaged_cache() {
        TEST_BUSY_TIMEOUT.set(Duration::from_millis(50));
        let path = temp_db_path("damaged_busy");
        drop(LocalCache::new(path.clone(), Some(CacheKey::new([1; 32]))).expect("cache"));
        damage_page(&path, READ_BY_THE_SCHEMA_SETUP);
        let before = std::fs::read(&path).unwrap();
        // Not opened through the registry, like a connection of another process.
        let other = open_keyed(&path, Some(&CacheKey::new([1; 32]))).unwrap();
        other.execute_batch("BEGIN IMMEDIATE").unwrap();

        let error =
            reset_unreadable_cache(&path, Some(CacheKey::new([1; 32]))).expect_err("busy file");
        let code = error
            .downcast_ref::<rusqlite::Error>()
            .and_then(rusqlite::Error::sqlite_error_code);
        assert_eq!(code, Some(rusqlite::ErrorCode::DatabaseBusy), "{error:#}");
        assert_eq!(std::fs::read(&path).unwrap(), before);
        drop(other);
        assert_reset_starts_over(&path);
    }

    /// The main file goes last, so a stop between the renames leaves a file that the
    /// next reset still recognizes.
    #[test]
    fn reset_can_be_repeated_after_a_stop_between_the_renames() {
        let path = cache_with_leftover_wal("reset_halfway", [1; 32], true);
        let main = std::fs::read(&path).unwrap();
        for extra in ["-wal", "-shm"] {
            std::fs::rename(
                aside_name(&path, extra, ""),
                aside_name(&path, extra, ".unreadable-1"),
            )
            .unwrap();
        }

        let aside = reset_unreadable_cache(&path, Some(CacheKey::new([2; 32]))).expect("repeated");
        assert!(!path.exists());
        assert_eq!(
            std::fs::read(aside_name(&path, "", &aside.suffix)).unwrap(),
            main
        );
        for file in std::fs::read_dir(path.parent().unwrap()).unwrap().flatten() {
            let name = file.file_name().to_string_lossy().into_owned();
            let base = path.file_name().unwrap().to_string_lossy().into_owned();
            if name.starts_with(&base) {
                let _ = std::fs::remove_file(file.path());
            }
        }
    }

    /// What is left of a cache whose main file is gone is still a cache: the phone and
    /// the desktop count it, and would offer the reset again and again.
    #[test]
    fn reset_sets_leftover_sidecars_aside_and_the_cache_is_gone() {
        // With the key that made it, without a key, and with only the `-wal`.
        for (key, with_shm) in [
            (Some(CacheKey::new([1; 32])), true),
            (None, true),
            (None, false),
        ] {
            let path = cache_with_leftover_wal("reset_leftovers", [1; 32], with_shm);
            std::fs::remove_file(&path).unwrap();
            let wal = std::fs::read(aside_name(&path, "-wal", "")).unwrap();
            let shm = with_shm.then(|| std::fs::read(aside_name(&path, "-shm", "")).unwrap());

            let aside = reset_unreadable_cache(&path, key).expect("reset");
            for extra in ["", "-wal", "-shm"] {
                let file = aside_name(&path, extra, "");
                assert!(!file.try_exists().unwrap(), "{}", file.display());
            }
            assert!(!aside_name(&path, "", &aside.suffix).exists());
            let moved = std::fs::read(aside_name(&path, "-wal", &aside.suffix)).unwrap();
            assert_eq!(moved, wal);
            let moved = std::fs::read(aside_name(&path, "-shm", &aside.suffix)).ok();
            assert_eq!(moved, shm);
            for extra in ["-wal", "-shm"] {
                let _ = std::fs::remove_file(aside_name(&path, extra, &aside.suffix));
            }
        }
    }

    #[test]
    fn reset_of_leftover_sidecars_refuses_a_wal_that_cannot_be_read() {
        let path = temp_db_path("reset_leftover_unreadable");
        let wal = aside_name(&path, "-wal", "");
        std::fs::create_dir(&wal).unwrap();
        let error = reset_unreadable_cache(&path, None).expect_err("a folder is no log");
        assert!(format!("{error:#}").contains("read"), "{error:#}");
        assert!(wal.is_dir());
        std::fs::remove_dir(&wal).unwrap();
    }

    #[test]
    fn reset_of_a_missing_cache_creates_nothing() {
        let folder = std::env::temp_dir().join(format!("kamori-reset-{}", Uuid::new_v4()));
        reset_unreadable_cache(&folder.join("cache.sqlite"), Some(CacheKey::new([1; 32])))
            .expect("no folder");
        assert!(!folder.exists());
        std::fs::create_dir(&folder).unwrap();
        reset_unreadable_cache(&folder.join("cache.sqlite"), Some(CacheKey::new([1; 32])))
            .expect("no file");
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0);
        std::fs::remove_dir(&folder).unwrap();
    }

    #[test]
    fn concurrent_writers_do_not_fail() {
        let db_path = temp_db_path("concurrent_writers");
        let start = std::sync::Barrier::new(8);
        std::thread::scope(|threads| {
            for writer in 0..8 {
                let (db_path, start) = (&db_path, &start);
                threads.spawn(move || {
                    // The first opens race too, not only the writes.
                    start.wait();
                    let cache = LocalCache::new(db_path.clone(), Some(CacheKey::new([1; 32])))
                        .expect("open");
                    for seq in 1..=100 {
                        cache
                            .advance_last_seq(&format!("space:{writer}"), seq)
                            .expect("store cursor");
                    }
                });
            }
        });
        let cache = LocalCache::new(db_path.clone(), Some(CacheKey::new([1; 32]))).expect("reopen");
        for writer in 0..8 {
            assert_eq!(
                cache.load_last_seq(&format!("space:{writer}")).unwrap(),
                100
            );
        }
        drop(cache);
        remove_cache(&db_path);
    }

    #[test]
    fn cache_uses_the_raw_key() {
        let db_path = temp_db_path("raw_key");
        let key = [0xab; 32];
        let cache =
            LocalCache::new(db_path.clone(), Some(CacheKey::new(key))).expect("encrypted cache");
        cache
            .upsert_lww(&LocalResource {
                collection_id: "personal".into(),
                resource_id: "alice.vcf".into(),
                kind: DavResourceKind::Contact,
                payload: "BEGIN:VCARD".into(),
                etag: "etag1".into(),
                updated_at_ms: 1000,
            })
            .unwrap();
        drop(cache);

        // A raw key skips PBKDF2, so an independent connection must read the file
        // with exactly the `x'<hex>'` form and nothing else.
        let conn = open_connection(&db_path).unwrap();
        conn.execute_batch(&format!("PRAGMA key = \"x'{}'\";", hex::encode(key)))
            .unwrap();
        let rows: i64 = conn
            .query_row("SELECT count(*) FROM contacts", [], |row| row.get(0))
            .unwrap();
        assert_eq!(rows, 1);
        drop(conn);
        let _ = std::fs::remove_file(db_path);
    }

    #[test]
    fn sync_cursor_is_scoped_per_workspace() {
        let db_path = temp_db_path("sync_cursor_is_scoped_per_workspace");
        let cache = LocalCache::new(db_path.clone(), None).expect("cache");

        cache
            .advance_last_seq("workspace:personal", 10)
            .expect("store personal");
        cache
            .advance_last_seq("workspace:11111111-1111-1111-1111-111111111111", 77)
            .expect("store workspace");

        let personal = cache
            .load_last_seq("workspace:personal")
            .expect("load personal");
        let workspace = cache
            .load_last_seq("workspace:11111111-1111-1111-1111-111111111111")
            .expect("load workspace");
        let unknown = cache
            .load_last_seq("workspace:22222222-2222-2222-2222-222222222222")
            .expect("load unknown");

        assert_eq!(personal, 10);
        assert_eq!(workspace, 77);
        assert_eq!(unknown, 0);

        let _ = std::fs::remove_file(db_path);
    }

    #[test]
    fn advancing_sync_cursor_never_moves_it_backwards() {
        let db_path = temp_db_path("advance_sync_cursor");
        let cache = LocalCache::new(db_path.clone(), None).expect("cache");
        let scope = "space:current-state";

        cache.advance_last_seq(scope, 40).expect("advance cursor");
        cache
            .advance_last_seq(scope, 12)
            .expect("ignore older boundary");

        assert_eq!(cache.load_last_seq(scope).expect("load cursor"), 40);
        let _ = std::fs::remove_file(db_path);
    }

    #[test]
    fn operation_acknowledgement_preserves_highest_server_sequence() {
        let db_path = temp_db_path("operation_acknowledgement");
        let cache = LocalCache::new(db_path.clone(), None).expect("cache");
        let client_op_id = Uuid::new_v4();
        cache
            .write(|tx| {
                upsert_operation_state(
                    tx,
                    &CachedOperationState {
                        client_op_id,
                        space_seq: 0,
                        collection_id: "space".to_string(),
                        stream_id: Uuid::new_v4(),
                        logical_resource_id: "task.ics".to_string(),
                        materialized_resource_id: "task.ics".to_string(),
                        kind: DavResourceKind::Calendar,
                        payload: Some("BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n".to_string()),
                        deleted: false,
                        parent_operation_id: None,
                        seed_projection_resource_id: None,
                    },
                )
            })
            .expect("store local operation");
        cache
            .write(|tx| {
                upsert_operation_state(
                    tx,
                    &CachedOperationState {
                        client_op_id,
                        space_seq: 9,
                        collection_id: "other-space".to_string(),
                        stream_id: Uuid::new_v4(),
                        logical_resource_id: "other.ics".to_string(),
                        materialized_resource_id: "other.ics".to_string(),
                        kind: DavResourceKind::Calendar,
                        payload: Some("BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n".to_string()),
                        deleted: false,
                        parent_operation_id: None,
                        seed_projection_resource_id: None,
                    },
                )
            })
            .expect("store same operation id in another space");

        cache
            .write(|tx| acknowledge_operation(tx, "space", client_op_id, 42))
            .expect("acknowledge operation");
        cache
            .write(|tx| acknowledge_operation(tx, "space", client_op_id, 7))
            .expect("ignore stale acknowledgement");

        let stored = cache
            .load_operation_state("space", client_op_id)
            .expect("load operation")
            .expect("operation exists");
        assert_eq!(stored.space_seq, 42);
        assert_eq!(
            cache
                .load_operation_state("other-space", client_op_id)
                .expect("load other operation")
                .expect("other operation exists")
                .space_seq,
            9
        );

        let _ = std::fs::remove_file(db_path);
    }

    #[test]
    fn outbox_is_scoped_per_space() {
        let db_path = temp_db_path("outbox_scope");
        let cache = LocalCache::new(db_path.clone(), None).expect("cache");
        let client_op_id = Uuid::new_v4();
        let first = test_envelope(Uuid::new_v4(), client_op_id);
        let second = test_envelope(Uuid::new_v4(), client_op_id);
        cache
            .write(|tx| queue_operation(tx, &first, 1))
            .expect("queue first space");
        cache
            .write(|tx| queue_operation(tx, &second, 2))
            .expect("queue same id in another space");
        let queued = cache.list_queued_operations().expect("list scoped outbox");
        assert_eq!(queued.len(), 2);
        assert!(queued.iter().any(|item| item.space_id == first.space_id));
        assert!(queued.iter().any(|item| item.space_id == second.space_id));

        cache
            .write(|tx| outbox::confirm(tx, first.space_id, client_op_id, 1))
            .expect("remove only first space item");
        let remaining = cache
            .list_queued_operations()
            .expect("list remaining outbox");
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].space_id, second.space_id);

        let _ = std::fs::remove_file(db_path);
    }

    #[test]
    fn outbox_preserves_insertion_order_when_timestamps_match() {
        let db_path = temp_db_path("outbox_insertion_order");
        let cache = LocalCache::new(db_path.clone(), None).expect("cache");
        let space_id = Uuid::new_v4();
        let first = test_envelope(space_id, Uuid::new_v4());
        let second = test_envelope(space_id, Uuid::new_v4());

        cache
            .write(|tx| queue_operation(tx, &first, 7))
            .expect("queue parent");
        cache
            .write(|tx| queue_operation(tx, &second, 7))
            .expect("queue child");

        let queued = cache.list_queued_operations().expect("list outbox");
        assert_eq!(queued.len(), 2);
        assert_eq!(queued[0].client_op_id, first.client_op_id);
        assert_eq!(queued[1].client_op_id, second.client_op_id);
        let _ = std::fs::remove_file(db_path);
    }

    #[test]
    fn quarantined_envelope_is_deduplicated_per_space_and_operation() {
        let db_path = temp_db_path("quarantined_envelope");
        let cache = LocalCache::new(db_path.clone(), None).expect("cache");
        let space_id = Uuid::new_v4();
        let client_op_id = Uuid::new_v4();
        let envelope = test_envelope(space_id, client_op_id);

        cache
            .write(|tx| quarantine_operation(tx, &envelope, 4, "invalid_ciphertext"))
            .expect("quarantine first");
        cache
            .write(|tx| quarantine_operation(tx, &envelope, 7, "invalid_operation"))
            .expect("update quarantine");

        assert_eq!(
            cache
                .quarantined_reason(space_id, client_op_id)
                .expect("read quarantine")
                .as_deref(),
            Some("invalid_operation")
        );
        let pending = cache
            .read(|conn| quarantined_operations(conn, space_id))
            .expect("list quarantine");
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].0.client_op_id, client_op_id);
        assert_eq!(pending[0].1, 7);
        assert_eq!(pending[0].2, "invalid_operation");
        cache
            .write(|tx| remove_quarantined_operation(tx, space_id, client_op_id))
            .expect("remove quarantine");
        assert!(
            cache
                .read(|conn| quarantined_operations(conn, space_id))
                .expect("list removed quarantine")
                .is_empty()
        );
        let _ = std::fs::remove_file(db_path);
    }

    #[cfg(feature = "local-bridge")]
    #[test]
    fn graph_reconciliation_does_not_emit_noop_dav_changes() {
        let db_path = temp_db_path("graph_reconciliation_changes");
        let cache = LocalCache::new(db_path.clone(), None).expect("cache");
        let stream_id = Uuid::new_v4();
        let operation_id = Uuid::new_v4();
        let payload =
            format!("BEGIN:VCARD\r\nVERSION:4.0\r\nUID:{stream_id}\r\nFN:Alice\r\nEND:VCARD\r\n");
        cache
            .write(|tx| {
                upsert_operation_state(
                    tx,
                    &CachedOperationState {
                        client_op_id: operation_id,
                        space_seq: 1,
                        collection_id: "space".to_string(),
                        stream_id,
                        logical_resource_id: format!("{stream_id}.vcf"),
                        materialized_resource_id: format!("{stream_id}.vcf"),
                        kind: DavResourceKind::Contact,
                        payload: Some(payload),
                        deleted: false,
                        parent_operation_id: None,
                        seed_projection_resource_id: None,
                    },
                )
            })
            .expect("store state");
        cache
            .write(|tx| {
                reconcile_pim_stream(
                    tx,
                    "space",
                    stream_id,
                    &format!("{stream_id}.vcf"),
                    DavResourceKind::Contact,
                )
            })
            .expect("first reconcile");
        let first_revision = cache
            .latest_dav_revision(DavResourceKind::Contact, "space")
            .expect("first revision");
        cache
            .write(|tx| {
                reconcile_pim_stream(
                    tx,
                    "space",
                    stream_id,
                    &format!("{stream_id}.vcf"),
                    DavResourceKind::Contact,
                )
            })
            .expect("second reconcile");
        assert_eq!(
            cache
                .latest_dav_revision(DavResourceKind::Contact, "space")
                .expect("second revision"),
            first_revision
        );
        let _ = std::fs::remove_file(db_path);
    }

    #[cfg(feature = "local-bridge")]
    #[test]
    fn dav_change_journal_records_updates_and_tombstones_atomically() {
        let db_path = temp_db_path("dav_change_journal");
        let cache = LocalCache::new(db_path.clone(), None).expect("cache");
        let original = LocalResource {
            kind: DavResourceKind::Calendar,
            collection_id: "space".to_string(),
            resource_id: "meeting.ics".to_string(),
            payload: "BEGIN:VCALENDAR\nEND:VCALENDAR".to_string(),
            etag: "one".to_string(),
            updated_at_ms: 1,
        };
        let updated = LocalResource {
            etag: "two".to_string(),
            updated_at_ms: 2,
            ..original.clone()
        };

        cache.upsert_lww(&original).expect("insert");
        let first_revision = cache
            .latest_dav_revision(DavResourceKind::Calendar, "space")
            .expect("first revision");
        cache.upsert_lww(&updated).expect("update");
        cache
            .write(|tx| delete_resource(tx, DavResourceKind::Calendar, "space", "meeting.ics"))
            .expect("delete");

        let changes = cache
            .list_dav_changes_since(DavResourceKind::Calendar, "space", first_revision)
            .expect("changes");
        assert_eq!(changes.len(), 2);
        assert!(!changes[0].deleted);
        assert!(changes[1].deleted);
        assert!(changes[1].revision > changes[0].revision);

        let _ = std::fs::remove_file(db_path);
    }

    #[test]
    fn web_cache_key_and_salt_are_derived_and_distinct() {
        let master = [0x42; 32];
        // HKDF-SHA256 with an empty salt, computed independently with Node's
        // `hkdfSync('sha256', master, Buffer.alloc(0), label, length)`.
        let expected_key = "ddbb1f13621bdc46168bdb98ecf601cd7887c277df097ec4307a19b8997c13f5";
        let expected_salt = "1539fdd52d32b5be161dc3693f92a9be";
        let key = web_cache_key(&master);
        assert_eq!(hex::encode(key.key()), expected_key);
        assert_eq!(hex::encode(web_cache_salt(&master)), expected_salt);
        assert_eq!(key.salt(), Some(&web_cache_salt(&master)));
        assert_ne!(key.key(), &master);
        assert_ne!(&key.key()[..16], web_cache_salt(&master).as_slice());
        let other = web_cache_key(&[0x43; 32]);
        assert_ne!(other.key(), key.key());
        assert_ne!(other.salt(), key.salt());
    }

    #[test]
    fn explicit_salt_is_used_by_sqlcipher() {
        let path = temp_db_path("explicit_salt");
        let salt = [0xa5; 16];
        let key = CacheKey::with_salt([0x11; 32], salt);
        let cache = LocalCache::new(path.clone(), Some(key)).unwrap();
        let stored: String = cache
            .read(|conn| Ok(conn.pragma_query_value(None, "cipher_salt", |row| row.get(0))?))
            .unwrap();
        assert_eq!(stored, hex::encode(salt));
        drop(cache);
        assert_eq!(&std::fs::read(&path).unwrap()[..16], salt.as_slice());
        // The file keeps its salt: the key alone opens it as well.
        drop(LocalCache::new(path.clone(), Some(CacheKey::new([0x11; 32]))).unwrap());
        drop(LocalCache::new(path.clone(), Some(key)).unwrap());
        for file in std::iter::once(path.clone()).chain(sidecars(&path)) {
            let _ = std::fs::remove_file(file);
        }
    }

    /// The browser's cache keeps a rollback journal. A key is proven without
    /// replaying it, so a cache that the key does not open stays as it was.
    #[test]
    fn a_wrong_key_is_proven_without_touching_a_hot_journal() {
        let path = temp_db_path("hot_journal");
        let journal = PathBuf::from(format!("{}-journal", path.display()));
        let right = CacheKey::with_salt([0x21; 32], [0x22; 16]);
        {
            let conn = open_keyed(&path, Some(&right)).unwrap();
            conn.execute_batch(
                "PRAGMA journal_mode = DELETE; CREATE TABLE filler (value BLOB);
                 WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 300)
                 INSERT INTO filler SELECT randomblob(1000) FROM n;",
            )
            .unwrap();
            // A small page cache writes changed pages before the commit, as a crash
            // in the middle of a large write leaves them.
            conn.execute_batch(
                "PRAGMA cache_size = 5; BEGIN IMMEDIATE; UPDATE filler SET value = randomblob(1000);",
            )
            .unwrap();
            let crashed = temp_db_path("hot_journal_crashed");
            std::fs::copy(&path, &crashed).unwrap();
            std::fs::copy(&journal, format!("{}-journal", crashed.display())).unwrap();
            conn.execute_batch("ROLLBACK").unwrap();
            drop(conn);
            for file in [path.clone(), journal.clone()] {
                let _ = std::fs::remove_file(file);
            }
            std::fs::rename(&crashed, &path).unwrap();
            std::fs::rename(format!("{}-journal", crashed.display()), &journal).unwrap();
        }
        let before = (
            std::fs::read(&path).unwrap(),
            std::fs::read(&journal).unwrap(),
        );
        let wrong = CacheKey::with_salt([0x31; 32], [0x22; 16]);
        for _ in 0..2 {
            let error = prove_key_without_writing(&path, &wrong).unwrap_err();
            assert!(matches!(
                error.downcast_ref(),
                Some(CacheOpenError::Unreadable)
            ));
            assert_eq!(std::fs::read(&path).unwrap(), before.0);
            assert_eq!(std::fs::read(&journal).unwrap(), before.1);
        }
        prove_key_without_writing(&path, &right).unwrap();
        assert_eq!(std::fs::read(&journal).unwrap(), before.1);
        // The right key then replays the journal as SQLite always does.
        let conn = open_keyed(&path, Some(&right)).unwrap();
        let count: i64 = conn
            .query_row("SELECT count(*) FROM filler", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 300);
        drop(conn);
        assert!(!journal.exists());
        // A file that is not there yet is proven by nothing and stays absent.
        let missing = temp_db_path("hot_journal_missing");
        prove_key_without_writing(&missing, &right).unwrap();
        assert!(!missing.exists());
        let _ = std::fs::remove_file(path);
    }
}
