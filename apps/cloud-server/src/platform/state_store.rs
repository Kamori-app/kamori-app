//! Valkey-backed state store for ephemeral auth states.

use redis::aio::{ConnectionManager, ConnectionManagerConfig};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{OnceCell, RwLock};

/// Errors produced by the state store.
#[derive(Debug, thiserror::Error)]
pub enum StateStoreError {
    /// Backend error wrapper.
    #[error("backend error: {0}")]
    Backend(String),
    /// Serialization error wrapper.
    #[error("serialization error: {0}")]
    Serialization(String),
}

/// Configuration for Valkey state storage.
#[derive(Clone, Debug)]
pub struct ValkeyConfig {
    /// Connection URL (e.g. valkey://host:6379/0).
    pub url: String,
    /// Key prefix for namespacing.
    pub key_prefix: String,
    /// Default TTL for stored states.
    pub default_ttl: Duration,
}

impl ValkeyConfig {
    /// Builds a new config with a prefix and ttl.
    pub fn new(
        url: impl Into<String>,
        key_prefix: impl Into<String>,
        default_ttl: Duration,
    ) -> Self {
        Self {
            url: url.into(),
            key_prefix: key_prefix.into(),
            default_ttl,
        }
    }
}

/// A simple interface for storing ephemeral auth state.
#[async_trait::async_trait]
pub trait StateStore: Send + Sync {
    /// Stores a value by key with a TTL.
    async fn put(&self, key: &str, value: &[u8], ttl: Duration) -> Result<(), StateStoreError>;

    /// Stores a value only when the key does not already exist.
    async fn put_if_absent(
        &self,
        key: &str,
        value: &[u8],
        ttl: Duration,
    ) -> Result<bool, StateStoreError>;

    /// Loads a value by key.
    async fn get(&self, key: &str) -> Result<Option<Vec<u8>>, StateStoreError>;

    /// Deletes a value by key.
    async fn delete(&self, key: &str) -> Result<(), StateStoreError>;

    /// Atomically removes and returns a value when it exists and is unexpired.
    async fn take(&self, key: &str) -> Result<Option<Vec<u8>>, StateStoreError>;

    /// Replaces an unexpired value only when its bytes still match `expected`.
    async fn compare_and_set(
        &self,
        key: &str,
        expected: &[u8],
        value: &[u8],
        ttl: Duration,
    ) -> Result<bool, StateStoreError>;

    /// Atomically increments a counter and applies TTL when it is first created.
    async fn increment(&self, key: &str, ttl: Duration) -> Result<u64, StateStoreError>;

    /// Atomically adds weighted request units and sets TTL on first creation.
    async fn increment_by(
        &self,
        key: &str,
        amount: u64,
        ttl: Duration,
    ) -> Result<u64, StateStoreError>;

    /// Atomically adds an amount to every key in one call and returns the new
    /// counts in order. The TTL is applied only to keys the call creates.
    async fn increment_many(
        &self,
        keys: &[(&str, u64)],
        ttl: Duration,
    ) -> Result<Vec<u64>, StateStoreError>;

    /// Checks that the backend answers.
    async fn ping(&self) -> Result<(), StateStoreError>;
}

/// How long a failed connection attempt is remembered. During this time calls
/// fail at once instead of waiting for another attempt.
const CONNECT_FAILURE_MEMORY: Duration = Duration::from_secs(2);
/// Time limit for opening one connection.
const CONNECTION_TIMEOUT: Duration = Duration::from_secs(1);
/// Time limit for one reply.
const RESPONSE_TIMEOUT: Duration = Duration::from_millis(500);

/// Valkey-backed state store implementation. It keeps one connection that
/// reconnects by itself and is shared by all calls.
pub struct ValkeyStore {
    client: redis::Client,
    connection: OnceCell<ConnectionManager>,
    last_connect_failure: Mutex<Option<Instant>>,
    connect_attempts: AtomicU64,
    prefix: String,
    default_ttl: Duration,
}

impl ValkeyStore {
    /// Creates a new Valkey store from config. It does not connect yet.
    pub fn new(config: ValkeyConfig) -> Result<Self, StateStoreError> {
        let client = redis::Client::open(config.url.clone())
            .map_err(|e| StateStoreError::Backend(e.to_string()))?;
        Ok(Self {
            client,
            connection: OnceCell::new(),
            last_connect_failure: Mutex::new(None),
            connect_attempts: AtomicU64::new(0),
            prefix: config.key_prefix,
            default_ttl: config.default_ttl,
        })
    }

    /// Builds a namespaced key.
    fn key(&self, raw: &str) -> String {
        format!("{}{}", self.prefix, raw)
    }

    /// Number of connection attempts made so far.
    #[cfg(test)]
    pub(crate) fn connection_attempts(&self) -> u64 {
        self.connect_attempts.load(Ordering::Relaxed)
    }

    fn recent_connect_failure(&self) -> bool {
        self.last_connect_failure
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_some_and(|at| at.elapsed() < CONNECT_FAILURE_MEMORY)
    }

    fn remember_connect_failure(&self) {
        *self
            .last_connect_failure
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Instant::now());
    }

    /// Returns the shared connection. The first call connects; after a failed
    /// attempt, calls fail at once for two seconds.
    pub async fn connection(&self) -> Result<ConnectionManager, StateStoreError> {
        if let Some(connection) = self.connection.get() {
            return Ok(connection.clone());
        }
        let connection = self
            .connection
            .get_or_try_init(|| async {
                // Callers queued behind a failed attempt fail without another one.
                if self.recent_connect_failure() {
                    return Err(StateStoreError::Backend(
                        "valkey connection failed recently".to_string(),
                    ));
                }
                self.connect_attempts.fetch_add(1, Ordering::Relaxed);
                let config = ConnectionManagerConfig::new()
                    .set_connection_timeout(Some(CONNECTION_TIMEOUT))
                    .set_response_timeout(Some(RESPONSE_TIMEOUT))
                    .set_number_of_retries(0);
                ConnectionManager::new_with_config(self.client.clone(), config)
                    .await
                    .map_err(|error| {
                        self.remember_connect_failure();
                        StateStoreError::Backend(error.to_string())
                    })
            })
            .await?;
        Ok(connection.clone())
    }
}

#[async_trait::async_trait]
impl StateStore for ValkeyStore {
    async fn put(&self, key: &str, value: &[u8], ttl: Duration) -> Result<(), StateStoreError> {
        let mut conn = self.connection().await?;

        let ttl = if ttl.is_zero() { self.default_ttl } else { ttl };
        let ttl_seconds = ttl.as_secs().max(1);

        let _: () = redis::cmd("SET")
            .arg(self.key(key))
            .arg(value)
            .arg("EX")
            .arg(ttl_seconds)
            .query_async(&mut conn)
            .await
            .map_err(|e| StateStoreError::Backend(e.to_string()))?;

        Ok(())
    }

    async fn put_if_absent(
        &self,
        key: &str,
        value: &[u8],
        ttl: Duration,
    ) -> Result<bool, StateStoreError> {
        let mut conn = self.connection().await?;
        let ttl = if ttl.is_zero() { self.default_ttl } else { ttl };
        let result: Option<String> = redis::cmd("SET")
            .arg(self.key(key))
            .arg(value)
            .arg("NX")
            .arg("EX")
            .arg(ttl.as_secs().max(1))
            .query_async(&mut conn)
            .await
            .map_err(|e| StateStoreError::Backend(e.to_string()))?;
        Ok(result.is_some())
    }

    async fn get(&self, key: &str) -> Result<Option<Vec<u8>>, StateStoreError> {
        let mut conn = self.connection().await?;

        let value: Option<Vec<u8>> = redis::cmd("GET")
            .arg(self.key(key))
            .query_async(&mut conn)
            .await
            .map_err(|e| StateStoreError::Backend(e.to_string()))?;

        Ok(value)
    }

    async fn delete(&self, key: &str) -> Result<(), StateStoreError> {
        let mut conn = self.connection().await?;

        let _: () = redis::cmd("DEL")
            .arg(self.key(key))
            .query_async(&mut conn)
            .await
            .map_err(|e| StateStoreError::Backend(e.to_string()))?;

        Ok(())
    }

    async fn take(&self, key: &str) -> Result<Option<Vec<u8>>, StateStoreError> {
        let mut conn = self.connection().await?;
        redis::cmd("GETDEL")
            .arg(self.key(key))
            .query_async(&mut conn)
            .await
            .map_err(|e| StateStoreError::Backend(e.to_string()))
    }

    async fn compare_and_set(
        &self,
        key: &str,
        expected: &[u8],
        value: &[u8],
        ttl: Duration,
    ) -> Result<bool, StateStoreError> {
        let mut conn = self.connection().await?;
        let ttl = if ttl.is_zero() { self.default_ttl } else { ttl };
        let script = redis::Script::new(
            "if redis.call('GET', KEYS[1]) == ARGV[1] then redis.call('SET', KEYS[1], ARGV[2], 'EX', ARGV[3]); return 1 else return 0 end",
        );
        let changed: i64 = script
            .key(self.key(key))
            .arg(expected)
            .arg(value)
            .arg(ttl.as_secs().max(1))
            .invoke_async(&mut conn)
            .await
            .map_err(|e| StateStoreError::Backend(e.to_string()))?;
        Ok(changed == 1)
    }

    async fn increment(&self, key: &str, ttl: Duration) -> Result<u64, StateStoreError> {
        self.increment_by(key, 1, ttl).await
    }

    async fn increment_by(
        &self,
        key: &str,
        amount: u64,
        ttl: Duration,
    ) -> Result<u64, StateStoreError> {
        let mut conn = self.connection().await?;
        let ttl = if ttl.is_zero() { self.default_ttl } else { ttl };
        let ttl_seconds = ttl.as_secs().max(1);
        let script = redis::Script::new(
            "local existed = redis.call('EXISTS', KEYS[1]); local value = redis.call('INCRBY', KEYS[1], ARGV[2]); if existed == 0 then redis.call('EXPIRE', KEYS[1], ARGV[1]); end; return value",
        );
        script
            .key(self.key(key))
            .arg(ttl_seconds)
            .arg(amount)
            .invoke_async(&mut conn)
            .await
            .map_err(|e| StateStoreError::Backend(e.to_string()))
    }

    async fn increment_many(
        &self,
        keys: &[(&str, u64)],
        ttl: Duration,
    ) -> Result<Vec<u64>, StateStoreError> {
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        let mut conn = self.connection().await?;
        let ttl = if ttl.is_zero() { self.default_ttl } else { ttl };
        // A plain EVAL, so a call is one command with no EVALSHA fallback.
        let mut command = redis::cmd("EVAL");
        command
            .arg(
                "local out = {}; for i, key in ipairs(KEYS) do local existed = redis.call('EXISTS', key); out[i] = redis.call('INCRBY', key, ARGV[i + 1]); if existed == 0 then redis.call('EXPIRE', key, ARGV[1]); end; end; return out",
            )
            .arg(keys.len());
        for (key, _) in keys {
            command.arg(self.key(key));
        }
        command.arg(ttl.as_secs().max(1));
        for (_, amount) in keys {
            command.arg(*amount);
        }
        command
            .query_async(&mut conn)
            .await
            .map_err(|e| StateStoreError::Backend(e.to_string()))
    }

    async fn ping(&self) -> Result<(), StateStoreError> {
        let mut conn = self.connection().await?;
        let _: String = redis::cmd("PING")
            .query_async(&mut conn)
            .await
            .map_err(|e| StateStoreError::Backend(e.to_string()))?;
        Ok(())
    }
}

/// In-memory state store for unit tests.
#[derive(Clone, Default)]
pub struct InMemoryStore {
    inner: Arc<RwLock<HashMap<String, MemoryEntry>>>,
    default_ttl: Duration,
}

#[derive(Clone)]
struct MemoryEntry {
    value: Vec<u8>,
    expires_at: Instant,
}

impl InMemoryStore {
    /// Creates a new in-memory store with a default TTL.
    pub fn new(default_ttl: Duration) -> Self {
        Self {
            inner: Arc::new(RwLock::new(HashMap::new())),
            default_ttl,
        }
    }
}

#[async_trait::async_trait]
impl StateStore for InMemoryStore {
    async fn put(&self, key: &str, value: &[u8], ttl: Duration) -> Result<(), StateStoreError> {
        let ttl = if ttl.is_zero() { self.default_ttl } else { ttl };
        let expires_at = Instant::now() + ttl;
        let mut guard = self.inner.write().await;
        guard.insert(
            key.to_string(),
            MemoryEntry {
                value: value.to_vec(),
                expires_at,
            },
        );
        Ok(())
    }

    async fn put_if_absent(
        &self,
        key: &str,
        value: &[u8],
        ttl: Duration,
    ) -> Result<bool, StateStoreError> {
        let ttl = if ttl.is_zero() { self.default_ttl } else { ttl };
        let mut guard = self.inner.write().await;
        if guard
            .get(key)
            .is_some_and(|entry| entry.expires_at > Instant::now())
        {
            return Ok(false);
        }
        guard.insert(
            key.to_string(),
            MemoryEntry {
                value: value.to_vec(),
                expires_at: Instant::now() + ttl,
            },
        );
        Ok(true)
    }

    async fn get(&self, key: &str) -> Result<Option<Vec<u8>>, StateStoreError> {
        let mut guard = self.inner.write().await;
        if let Some(entry) = guard.get(key) {
            if entry.expires_at <= Instant::now() {
                guard.remove(key);
                return Ok(None);
            }
            return Ok(Some(entry.value.clone()));
        }
        Ok(None)
    }

    async fn delete(&self, key: &str) -> Result<(), StateStoreError> {
        let mut guard = self.inner.write().await;
        guard.remove(key);
        Ok(())
    }

    async fn take(&self, key: &str) -> Result<Option<Vec<u8>>, StateStoreError> {
        let mut guard = self.inner.write().await;
        let Some(entry) = guard.remove(key) else {
            return Ok(None);
        };
        if entry.expires_at <= Instant::now() {
            return Ok(None);
        }
        Ok(Some(entry.value))
    }

    async fn compare_and_set(
        &self,
        key: &str,
        expected: &[u8],
        value: &[u8],
        ttl: Duration,
    ) -> Result<bool, StateStoreError> {
        let ttl = if ttl.is_zero() { self.default_ttl } else { ttl };
        let mut guard = self.inner.write().await;
        let now = Instant::now();
        let matches = guard
            .get(key)
            .is_some_and(|entry| entry.expires_at > now && entry.value == expected);
        if !matches {
            if guard.get(key).is_some_and(|entry| entry.expires_at <= now) {
                guard.remove(key);
            }
            return Ok(false);
        }
        guard.insert(
            key.to_string(),
            MemoryEntry {
                value: value.to_vec(),
                expires_at: now + ttl,
            },
        );
        Ok(true)
    }

    async fn increment(&self, key: &str, ttl: Duration) -> Result<u64, StateStoreError> {
        self.increment_by(key, 1, ttl).await
    }

    async fn increment_by(
        &self,
        key: &str,
        amount: u64,
        ttl: Duration,
    ) -> Result<u64, StateStoreError> {
        let ttl = if ttl.is_zero() { self.default_ttl } else { ttl };
        let mut guard = self.inner.write().await;
        let now = Instant::now();
        let entry = guard.entry(key.to_string()).or_insert_with(|| MemoryEntry {
            value: b"0".to_vec(),
            expires_at: now + ttl,
        });
        if entry.expires_at <= now {
            entry.value = b"0".to_vec();
            entry.expires_at = now + ttl;
        }
        let current = std::str::from_utf8(&entry.value)
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(0)
            .saturating_add(amount);
        entry.value = current.to_string().into_bytes();
        Ok(current)
    }

    async fn increment_many(
        &self,
        keys: &[(&str, u64)],
        ttl: Duration,
    ) -> Result<Vec<u64>, StateStoreError> {
        let ttl = if ttl.is_zero() { self.default_ttl } else { ttl };
        let mut guard = self.inner.write().await;
        let now = Instant::now();
        let mut counts = Vec::with_capacity(keys.len());
        for (key, amount) in keys {
            let entry = guard
                .entry((*key).to_string())
                .or_insert_with(|| MemoryEntry {
                    value: b"0".to_vec(),
                    expires_at: now + ttl,
                });
            if entry.expires_at <= now {
                entry.value = b"0".to_vec();
                entry.expires_at = now + ttl;
            }
            let current = std::str::from_utf8(&entry.value)
                .ok()
                .and_then(|value| value.parse::<u64>().ok())
                .unwrap_or(0)
                .saturating_add(*amount);
            entry.value = current.to_string().into_bytes();
            counts.push(current);
        }
        Ok(counts)
    }

    async fn ping(&self) -> Result<(), StateStoreError> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::time::sleep;

    #[tokio::test]
    async fn in_memory_store_put_get() {
        let store = InMemoryStore::new(Duration::from_secs(60));
        store.put("k", b"v", Duration::from_secs(1)).await.unwrap();
        let got = store.get("k").await.unwrap();
        assert_eq!(got, Some(b"v".to_vec()));
    }

    #[tokio::test]
    async fn in_memory_store_expires() {
        let store = InMemoryStore::new(Duration::from_millis(5));
        store
            .put("k", b"v", Duration::from_millis(5))
            .await
            .unwrap();
        sleep(Duration::from_millis(10)).await;
        let got = store.get("k").await.unwrap();
        assert!(got.is_none());
    }

    #[tokio::test]
    async fn in_memory_store_delete() {
        let store = InMemoryStore::new(Duration::from_secs(60));
        store.put("k", b"v", Duration::from_secs(1)).await.unwrap();
        store.delete("k").await.unwrap();
        let got = store.get("k").await.unwrap();
        assert!(got.is_none());
    }

    #[tokio::test]
    async fn in_memory_store_take_is_atomic_and_one_time() {
        let store = InMemoryStore::new(Duration::from_secs(60));
        store.put("k", b"v", Duration::from_secs(1)).await.unwrap();
        assert_eq!(store.take("k").await.unwrap(), Some(b"v".to_vec()));
        assert_eq!(store.take("k").await.unwrap(), None);
    }

    #[tokio::test]
    async fn in_memory_store_conditional_mutations_are_atomic() {
        let store = InMemoryStore::new(Duration::from_secs(60));
        assert!(
            store
                .put_if_absent("k", b"one", Duration::from_secs(1))
                .await
                .unwrap()
        );
        assert!(
            !store
                .put_if_absent("k", b"two", Duration::from_secs(1))
                .await
                .unwrap()
        );
        assert!(
            !store
                .compare_and_set("k", b"wrong", b"two", Duration::from_secs(1))
                .await
                .unwrap()
        );
        assert!(
            store
                .compare_and_set("k", b"one", b"two", Duration::from_secs(1))
                .await
                .unwrap()
        );
        assert_eq!(store.get("k").await.unwrap(), Some(b"two".to_vec()));
    }

    #[tokio::test]
    async fn in_memory_counter_increments_and_expires() {
        let store = InMemoryStore::new(Duration::from_secs(60));
        assert_eq!(
            store
                .increment("counter", Duration::from_millis(5))
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            store
                .increment("counter", Duration::from_millis(5))
                .await
                .unwrap(),
            2
        );
        sleep(Duration::from_millis(10)).await;
        assert_eq!(
            store
                .increment("counter", Duration::from_millis(5))
                .await
                .unwrap(),
            1
        );
    }

    #[tokio::test]
    async fn in_memory_increment_many_matches_the_contract() {
        let store = InMemoryStore::new(Duration::from_secs(60));
        assert!(
            store
                .increment_many(&[], Duration::from_secs(5))
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            store
                .increment_many(&[("a", 1), ("b", 3)], Duration::from_secs(5))
                .await
                .unwrap(),
            vec![1, 3]
        );
        assert_eq!(
            store
                .increment_many(&[("a", 1), ("b", 3)], Duration::from_secs(5))
                .await
                .unwrap(),
            vec![2, 6]
        );
        // The TTL is set only on a new key: "a" keeps its original expiry.
        let store = InMemoryStore::new(Duration::from_secs(60));
        let ttl = Duration::from_millis(200);
        store.increment_many(&[("a", 1)], ttl).await.unwrap();
        sleep(Duration::from_millis(120)).await;
        assert_eq!(
            store
                .increment_many(&[("a", 1), ("b", 1)], ttl)
                .await
                .unwrap(),
            vec![2, 1]
        );
        sleep(Duration::from_millis(120)).await;
        assert_eq!(
            store
                .increment_many(&[("a", 1), ("b", 1)], ttl)
                .await
                .unwrap(),
            vec![1, 2]
        );
    }

    async fn client_id(store: &ValkeyStore) -> Result<u64, StateStoreError> {
        let mut conn = store.connection().await?;
        redis::cmd("CLIENT")
            .arg("ID")
            .query_async(&mut conn)
            .await
            .map_err(|e| StateStoreError::Backend(e.to_string()))
    }

    #[tokio::test]
    async fn valkey_store_reuses_one_connection() {
        let store = crate::platform::test_support::test_valkey_store();
        let first = client_id(&store).await.expect("first CLIENT ID");
        for round in 0..100 {
            store
                .put(&format!("k{round}"), b"v", Duration::from_secs(5))
                .await
                .expect("put");
            assert_eq!(
                client_id(&store).await.expect("CLIENT ID"),
                first,
                "operation {round} used another connection"
            );
        }
    }

    #[tokio::test]
    async fn valkey_store_reconnects_after_the_connection_is_killed() {
        let store = crate::platform::test_support::test_valkey_store();
        let id = client_id(&store).await.expect("CLIENT ID");
        // CLIENT KILL skips the calling connection by default, so another
        // connection does the killing.
        let mut killer =
            redis::Client::open(crate::platform::test_support::required_test_valkey_url())
                .expect("killer client")
                .get_multiplexed_async_connection()
                .await
                .expect("killer connection");
        let killed: i64 = redis::cmd("CLIENT")
            .arg("KILL")
            .arg("ID")
            .arg(id)
            .query_async(&mut killer)
            .await
            .expect("CLIENT KILL");
        assert_eq!(killed, 1);
        let mut recovered = None;
        for _ in 0..3 {
            match client_id(&store).await {
                Ok(new_id) => {
                    recovered = Some(new_id);
                    break;
                }
                Err(_) => sleep(Duration::from_millis(100)).await,
            }
        }
        let new_id = recovered.expect("the store must reconnect within three attempts");
        assert_ne!(new_id, id);
    }

    async fn total_commands(store: &ValkeyStore, id: u64) -> u64 {
        let mut conn = store.connection().await.expect("connection");
        let listing: String = redis::cmd("CLIENT")
            .arg("LIST")
            .arg("ID")
            .arg(id)
            .query_async(&mut conn)
            .await
            .expect("CLIENT LIST");
        listing
            .split_whitespace()
            .find_map(|field| field.strip_prefix("tot-cmds="))
            .unwrap_or_else(|| panic!("CLIENT LIST has no tot-cmds field: {listing}"))
            .parse()
            .expect("tot-cmds is a number")
    }

    #[tokio::test]
    async fn increment_many_counts_both_keys_in_one_script() {
        let store = crate::platform::test_support::test_valkey_store();
        let id = client_id(&store).await.expect("CLIENT ID");
        let before = total_commands(&store, id).await;
        let counts = store
            .increment_many(
                &[("rate:api:x", 1), ("rate:auth:x", 1)],
                Duration::from_secs(60),
            )
            .await
            .expect("increment_many");
        assert_eq!(counts, vec![1, 1]);
        let after = total_commands(&store, id).await;
        // `tot-cmds` also counts what a script calls inside. `after - before`
        // includes the first CLIENT LIST (1) and the EVAL (1), plus EXISTS,
        // INCRBY and EXPIRE for each of the two new keys (6). Two separate
        // calls would cost one EVAL more.
        assert_eq!(
            after - before,
            1 + 1 + 6,
            "both counters must take exactly one EVAL"
        );
        let mut conn = store.connection().await.expect("connection");
        for key in ["rate:api:x", "rate:auth:x"] {
            let ttl: i64 = redis::cmd("TTL")
                .arg(store.key(key))
                .query_async(&mut conn)
                .await
                .expect("TTL");
            assert!((1..=60).contains(&ttl), "{key} ttl {ttl}");
        }
        let counts = store
            .increment_many(
                &[("rate:api:x", 2), ("rate:auth:x", 1)],
                Duration::from_secs(60),
            )
            .await
            .expect("increment_many again");
        assert_eq!(counts, vec![3, 2]);
    }
}
