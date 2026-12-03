//! The only place that opens local SQLite databases.

use rusqlite::Connection;
use std::{
    path::Path,
    sync::{Mutex, PoisonError},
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
