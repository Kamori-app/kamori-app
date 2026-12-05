//! The only place that opens local SQLite databases and knows which are open.

use super::types::CacheKey;
use anyhow::Result;
use rusqlite::Connection;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex, MutexGuard, PoisonError, Weak},
};

static SQLCIPHER_READY: Mutex<bool> = Mutex::new(false);

/// Opens a database after SQLCipher has finished its process-wide setup.
///
/// `sqlite3_initialize` marks SQLite as initialised before it runs SQLCipher's
/// `sqlcipher_extra_init`. Another thread that opens a database in that window
/// skips the setup, and applying its key fails. The first in-memory open returns
/// only after the setup is complete, so it runs alone under the lock.
pub(crate) fn open_connection(path: impl AsRef<Path>) -> rusqlite::Result<Connection> {
    {
        let mut ready = SQLCIPHER_READY
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if !*ready {
            Connection::open_in_memory()?;
            *ready = true;
        }
    }
    #[allow(clippy::disallowed_methods)]
    Connection::open(path)
}

/// The one connection this process has to a cache file, with the key that opened it.
pub(super) struct CacheInner {
    pub(super) conn: Mutex<Connection>,
    pub(super) key: Option<CacheKey>,
}

static OPEN_CACHES: LazyLock<Mutex<HashMap<PathBuf, Weak<CacheInner>>>> =
    LazyLock::new(Mutex::default);

/// Locks the list of cache files open in this process, keyed by [`registry_path`].
///
/// Connections are opened and closed only under this lock. While it is held, an
/// entry that upgrades means the file is open, and no such entry means that this
/// process has fully closed it. Never take it while holding a connection.
pub(super) fn open_caches() -> MutexGuard<'static, HashMap<PathBuf, Weak<CacheInner>>> {
    OPEN_CACHES.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One spelling per file. Only the folder is resolved: the file may not exist yet.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn registry_path(path: &Path) -> Result<PathBuf> {
    use anyhow::Context;
    let describe = || format!("open sqlite db at {}", path.display());
    let name = path
        .file_name()
        .context("the path has no file name")
        .with_context(describe)?;
    let folder = match path.parent() {
        Some(folder) if !folder.as_os_str().is_empty() => folder,
        _ => Path::new("."),
    };
    Ok(folder.canonicalize().with_context(describe)?.join(name))
}

/// The browser's storage has flat names with nothing to resolve, and `canonicalize`
/// is unsupported there: each name is its one spelling.
#[cfg(target_arch = "wasm32")]
pub(super) fn registry_path(path: &Path) -> Result<PathBuf> {
    Ok(path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_open_does_not_block_next_open() {
        let directory =
            std::env::temp_dir().join(format!("kamori-sqlite-open-{}", uuid::Uuid::new_v4()));
        let path = directory.join("cache.sqlite3");
        assert!(open_connection(&path).is_err());

        std::fs::create_dir(&directory).unwrap();
        let conn = open_connection(&path).unwrap();
        conn.pragma_update(None, "key", "synthetic-cache-key")
            .unwrap();
        conn.execute_batch("CREATE TABLE probe (id INTEGER PRIMARY KEY);")
            .unwrap();
        drop(conn);
        std::fs::remove_dir_all(&directory).unwrap();
    }
}
