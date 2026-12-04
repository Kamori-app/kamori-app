//! Process-crash coverage, not a claim of physical power-loss durability.
use super::*;
use serde::{Deserialize, Serialize};
use std::{
    io::Read,
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

const KEY: CacheKey = [0x5a; 32];
const SPACE: Uuid = Uuid::from_u128(41);
const RESOURCE: Uuid = Uuid::from_u128(42);
const ATTEMPT: Uuid = Uuid::from_u128(43);

fn config(path: PathBuf, endpoint: &str, refresh: &str) -> LocalBridgeConfig {
    LocalBridgeConfig::new(path, endpoint, "A0")
        .with_sqlite_key(KEY)
        .with_refresh_token(refresh)
        .with_device_identity(LocalDeviceIdentity {
            device_id: Uuid::from_u128(44),
            signing_private_key: [7; 32],
        })
}

// Invoked in a fresh OS process by the parent test. Never exits normally after
// the acknowledgement: the parent kills it without running Rust destructors.
#[tokio::test]
async fn crash_child() {
    let Ok(path) = std::env::var("KAMORI_DURABILITY_CHILD_PATH") else {
        return;
    };
    let endpoint = std::env::var("KAMORI_DURABILITY_CHILD_ENDPOINT").unwrap();
    let mode = std::env::var("KAMORI_DURABILITY_CHILD_MODE").unwrap();
    if mode == "pending" {
        let store =
            RefreshCredentialStore::start_session(&path, KEY, &endpoint, "alice", "A0", "T0")
                .unwrap();
        assert_eq!(store.begin_with_fallback("T0", ATTEMPT).unwrap(), ATTEMPT);
        // Keep the SQLCipher database open across the following committed writes.
        let _connection = cache::open_keyed(std::path::Path::new(&path), Some(&KEY)).unwrap();
        let runner = LocalBridgeRunner::new(config(PathBuf::from(&path), &endpoint, "T0")).unwrap();
        runner
            .register_collection_key_epoch_from(SPACE.to_string(), 1, [9; 32], 0)
            .await
            .unwrap();
        runner
            .upsert_pim_item(
                SPACE,
                RESOURCE,
                PimResourceKind::Task,
                BTreeMap::from([(
                    "title".into(),
                    PimValue::Text("Committed before SIGKILL".into()),
                )]),
            )
            .await
            .unwrap();
        assert_eq!(
            runner.state.cache.list_queued_operations().unwrap().len(),
            1
        );
        // Pull through the real verifier/materializer without retrying the
        // deliberately unavailable upload, retaining the local durable outbox.
        runner
            .state
            .sync_space(SPACE, &BTreeMap::from([(1, [9; 32])]))
            .await
            .unwrap();
        assert_eq!(runner.space_cursor(SPACE).await.unwrap(), 73);
        println!("committed:{mode}");
        std::io::stdout().flush().unwrap();
        loop {
            std::thread::park();
        }
    } else {
        let store = RefreshCredentialStore::open(&path, KEY, &endpoint, "T0", "alice").unwrap();
        assert_eq!(store.begin("T0").unwrap(), ATTEMPT);
        store.commit("T0", "A1", "T1").unwrap();
        store.commit("T1", "A2", "T2").unwrap();
        println!("committed:{mode}");
        std::io::stdout().flush().unwrap();
        loop {
            std::thread::park();
        }
    }
}

struct KillOnDrop(Child);
impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn crash_after_commit(path: &std::path::Path, endpoint: &str, mode: &str) {
    let mut child = KillOnDrop(
        Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "local_bridge_runner::durability_tests::crash_child",
                "--nocapture",
            ])
            .env("KAMORI_DURABILITY_CHILD_PATH", path)
            .env("KAMORI_DURABILITY_CHILD_ENDPOINT", endpoint)
            .env("KAMORI_DURABILITY_CHILD_MODE", mode)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let reader = BufReader::new(child.0.stdout.take().unwrap());
    let expected = format!("committed:{mode}");
    assert!(
        reader
            .lines()
            .map(|line| line.unwrap())
            .any(|line| line == expected),
        "child must acknowledge the committed production write before it is killed"
    );
    child.0.kill().unwrap();
    let status = child.0.wait().unwrap();
    assert!(!status.success());
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(status.signal(), Some(9), "actual abrupt SIGKILL");
    }
}

#[tokio::test]
async fn encrypted_commits_survive_sigkill_and_reject_unsupported_old_credentials() {
    let directory = std::env::temp_dir().join(format!("kamori-crash-{}", Uuid::new_v4()));
    std::fs::create_dir(&directory).unwrap();
    let path = directory.join("synthetic.sqlite3");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let probe = listener.try_clone().unwrap();
    let requests = Arc::new(AtomicUsize::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let captured = requests.clone();
    let stopped = stop.clone();
    let server = std::thread::spawn(move || {
        let mut uploaded = None;
        while !stopped.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut socket, _)) => {
                    socket.set_nonblocking(false).unwrap();
                    socket
                        .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                        .unwrap();
                    let mut bytes = Vec::new();
                    let mut buffer = [0; 8192];
                    let end = loop {
                        let count = socket.read(&mut buffer).unwrap();
                        assert!(count > 0);
                        bytes.extend_from_slice(&buffer[..count]);
                        if let Some(end) = bytes.windows(4).position(|chunk| chunk == b"\r\n\r\n") {
                            break end + 4;
                        }
                    };
                    let headers = String::from_utf8_lossy(&bytes[..end]).into_owned();
                    let length = headers
                        .lines()
                        .find_map(|line| {
                            line.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(|value| value.trim().parse::<usize>().unwrap())
                        })
                        .unwrap_or(0);
                    while bytes.len() < end + length {
                        let count = socket.read(&mut buffer).unwrap();
                        assert!(count > 0);
                        bytes.extend_from_slice(&buffer[..count]);
                    }
                    captured.fetch_add(1, Ordering::SeqCst);
                    let (status, body) = if headers.starts_with("POST /operations ") {
                        #[derive(Deserialize)]
                        struct Append {
                            envelope: OperationEnvelopeV1,
                        }
                        let request = Append::deserialize(
                            &mut rmp_serde::Deserializer::new(&bytes[end..end + length])
                                .with_human_readable(),
                        )
                        .unwrap();
                        uploaded = Some(request.envelope);
                        ("503 Service Unavailable", Vec::new())
                    } else if headers.starts_with(&format!("GET /spaces/{SPACE}/devices ")) {
                        #[derive(Serialize)]
                        struct Devices {
                            devices: Vec<cloud::CloudSpaceDevice>,
                        }
                        (
                            "200 OK",
                            msgpack(&Devices {
                                devices: vec![cloud::CloudSpaceDevice {
                                    device_id: Uuid::from_u128(44),
                                    signing_public_key: SigningKey::from_bytes(&[7; 32])
                                        .verifying_key()
                                        .to_bytes()
                                        .to_vec(),
                                }],
                            }),
                        )
                    } else {
                        assert!(headers.starts_with("GET /operations?"));
                        let after = headers.contains("since=73&");
                        assert!(after || headers.contains("since=0&"));
                        #[derive(Serialize)]
                        struct Page {
                            operations: Vec<cloud::CloudStoredOperation>,
                            next_cursor: u64,
                        }
                        (
                            "200 OK",
                            msgpack(&Page {
                                operations: if after {
                                    vec![]
                                } else {
                                    vec![cloud::CloudStoredOperation {
                                        space_seq: 73,
                                        received_at_unix_ms: 1,
                                        envelope: uploaded
                                            .clone()
                                            .expect("local operation reached peer"),
                                    }]
                                },
                                // A stale subsequent page must never move applied cursor backwards.
                                next_cursor: if after { 12 } else { 73 },
                            }),
                        )
                    };
                    write!(socket, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nContent-Type: application/msgpack\r\nConnection: close\r\n\r\n", body.len()).unwrap();
                    socket.write_all(&body).unwrap();
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(2))
                }
                Err(error) => panic!("{error}"),
            }
        }
    });
    crash_after_commit(&path, &endpoint, "pending");
    assert_eq!(
        requests.load(Ordering::SeqCst),
        4,
        "one upload, device directory and two cursor pages"
    );
    assert_ne!(&std::fs::read(&path).unwrap()[..16], b"SQLite format 3\0");
    let plaintext = sqlite::open_connection(&path).unwrap();
    assert!(
        plaintext
            .query_row("SELECT count(*) FROM sqlite_master", [], |row| row
                .get::<_, i64>(0))
            .is_err()
    );
    drop(plaintext);
    let store = RefreshCredentialStore::open(&path, KEY, &endpoint, "T0", "alice").unwrap();
    assert_eq!(
        store.begin_with_fallback("T0", Uuid::new_v4()).unwrap(),
        ATTEMPT
    );
    assert!(RefreshCredentialStore::open(&path, KEY, &endpoint, "T0", "bob").is_err());
    assert!(RefreshCredentialStore::open(&path, KEY, "http://127.0.0.1:9", "T0", "alice").is_err());
    let runner = LocalBridgeRunner::new(config(path.clone(), &endpoint, "T0")).unwrap();
    let resources = runner
        .list_cached_resources(SPACE, DavResourceKind::Calendar)
        .await
        .unwrap();
    assert_eq!(resources.len(), 1);
    assert!(
        resources[0]
            .payload
            .contains("SUMMARY:Committed before SIGKILL")
    );
    let queued = runner.state.cache.list_queued_operations().unwrap();
    assert_eq!(queued.len(), 1);
    println!(
        "durability: pending={ATTEMPT}, queued={}, applied_cursor=73",
        queued[0].client_op_id
    );
    let operation = PimOperationV1::decode(&queued[0].open(&[9; 32]).unwrap()).unwrap();
    assert!(matches!(operation, PimOperationV1::Upsert(ref item) if item.resource_id == RESOURCE));
    assert_eq!(runner.space_cursor(SPACE).await.unwrap(), 73);
    runner
        .register_collection_key_epoch_from(SPACE.to_string(), 1, [9; 32], 12)
        .await
        .unwrap();
    assert_eq!(runner.space_cursor(SPACE).await.unwrap(), 73);
    drop(runner);
    drop(store);
    crash_after_commit(&path, &endpoint, "rotated");
    assert!(LocalBridgeRunner::new(config(path.clone(), &endpoint, "T0")).is_err());
    stop.store(true, Ordering::SeqCst);
    server.join().unwrap();
    assert_eq!(
        probe.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock,
        "no unsupported-token connection may be queued for acceptance"
    );
    assert_eq!(
        requests.load(Ordering::SeqCst),
        4,
        "unsupported secure-store token must emit zero additional requests"
    );
    let store = RefreshCredentialStore::open(&path, KEY, &endpoint, "T1", "alice").unwrap();
    assert_eq!(
        store.recover("T1").unwrap(),
        Some(("A2".into(), "T2".into()))
    );
    let runner = LocalBridgeRunner::new(config(path.clone(), &endpoint, "T2")).unwrap();
    assert_eq!(runner.space_cursor(SPACE).await.unwrap(), 73);
    assert_eq!(
        runner.state.cache.list_queued_operations().unwrap()[0].client_op_id,
        queued[0].client_op_id
    );
    drop(runner);
    drop(store);
    std::fs::remove_dir_all(directory).unwrap();
}

fn msgpack(value: &impl Serialize) -> Vec<u8> {
    let mut bytes = Vec::new();
    value
        .serialize(
            &mut rmp_serde::Serializer::new(&mut bytes)
                .with_struct_map()
                .with_human_readable(),
        )
        .unwrap();
    bytes
}

/// Everything one edit writes: the queue, the version graph and the projection.
const WRITTEN_TABLES: [&str; 5] = [
    "operation_outbox",
    "operation_states",
    "resource_heads",
    "calendars",
    "dav_changes",
];

/// A runner whose cloud endpoint refuses connections, so edits stay queued.
async fn offline_runner() -> (LocalBridgeRunner, PathBuf) {
    let path = std::env::temp_dir().join(format!("kamori-atomic-{}.sqlite3", Uuid::new_v4()));
    let runner = LocalBridgeRunner::new(config(path.clone(), "http://127.0.0.1:9", "T0")).unwrap();
    runner
        .register_collection_key_epoch_from(SPACE.to_string(), 1, [9; 32], 0)
        .await
        .unwrap();
    (runner, path)
}

async fn upsert_title(runner: &LocalBridgeRunner, title: &str) -> Result<Uuid> {
    runner
        .upsert_pim_item(
            SPACE,
            RESOURCE,
            PimResourceKind::Task,
            BTreeMap::from([("title".into(), PimValue::Text(title.into()))]),
        )
        .await
}

async fn visible_payloads(runner: &LocalBridgeRunner) -> Vec<String> {
    runner
        .list_cached_resources(SPACE, DavResourceKind::Calendar)
        .await
        .unwrap()
        .into_iter()
        .map(|resource| resource.payload)
        .collect()
}

type WrittenRows = Vec<(&'static str, Vec<rusqlite::types::Value>)>;

fn written_rows(runner: &LocalBridgeRunner) -> WrittenRows {
    runner
        .state
        .cache
        .read(|conn| {
            let mut rows = Vec::new();
            for table in WRITTEN_TABLES {
                let mut statement =
                    conn.prepare(&format!("SELECT * FROM {table} ORDER BY rowid"))?;
                let columns = statement.column_count();
                let found = statement.query_map([], |row| {
                    (0..columns)
                        .map(|column| row.get(column))
                        .collect::<rusqlite::Result<Vec<_>>>()
                })?;
                for row in found {
                    rows.push((table, row?));
                }
            }
            Ok(rows)
        })
        .unwrap()
}

fn assert_rows_unchanged(runner: &LocalBridgeRunner, before: &WrittenRows, context: &str) {
    let after = written_rows(runner);
    let count = |rows: &WrittenRows| {
        WRITTEN_TABLES.map(|table| rows.iter().filter(|(name, _)| *name == table).count())
    };
    assert!(
        after == *before,
        "{context}: rows in {WRITTEN_TABLES:?} were {:?}, now {:?}",
        count(before),
        count(&after)
    );
}

/// Makes the next write to `table` fail. Deleting an item removes its projection
/// row without inserting one, so deletions are covered as well.
fn interrupt_writes_to(runner: &LocalBridgeRunner, table: &str) {
    runner
        .state
        .cache
        .write(|tx| {
            Ok(tx.execute_batch(&format!(
                "CREATE TRIGGER interrupted BEFORE INSERT ON {table} BEGIN SELECT RAISE(ABORT, 'interrupted'); END;
                 CREATE TRIGGER interrupted_delete BEFORE DELETE ON {table} BEGIN SELECT RAISE(ABORT, 'interrupted'); END;"
            ))?)
        })
        .unwrap();
}

fn resume_writes(runner: &LocalBridgeRunner) {
    runner
        .state
        .cache
        .write(|tx| {
            Ok(tx.execute_batch("DROP TRIGGER interrupted; DROP TRIGGER interrupted_delete;")?)
        })
        .unwrap();
}

/// The sync code tells a storage failure from bad data by this type.
fn assert_interrupted(error: &anyhow::Error, context: &str) {
    assert!(
        error.downcast_ref::<rusqlite::Error>().is_some(),
        "{context}: {error:?}"
    );
    assert!(error.to_string().contains("interrupted"), "{context}");
}

fn remove_cache(runner: LocalBridgeRunner, path: PathBuf) {
    drop(runner);
    std::fs::remove_file(path).unwrap();
}

#[derive(Clone, Copy, Debug)]
enum LocalEdit {
    Create,
    Delete,
    #[cfg(feature = "local-bridge")]
    DavPut,
    #[cfg(feature = "local-bridge")]
    DavDelete,
}

impl LocalEdit {
    const ALL: &[Self] = &[
        Self::Create,
        Self::Delete,
        #[cfg(feature = "local-bridge")]
        Self::DavPut,
        #[cfg(feature = "local-bridge")]
        Self::DavDelete,
    ];

    async fn run(self, runner: &LocalBridgeRunner) -> Result<()> {
        match self {
            Self::Create => upsert_title(runner, "Created").await.map(drop),
            Self::Delete => runner
                .delete_pim_item(SPACE, RESOURCE, PimResourceKind::Task)
                .await
                .map(drop),
            #[cfg(feature = "local-bridge")]
            Self::DavPut => runner
                .state
                .put_resource_and_push(DavPutRequest {
                    kind: DavResourceKind::Calendar,
                    collection_id: SPACE.to_string(),
                    resource_id: format!("{RESOURCE}.ics"),
                    payload: visible_payloads(runner).await[0].replace("Original", "Replaced"),
                    updated_at_ms: 1,
                    if_match: Some(DavIfMatch::Any),
                    require_absence: false,
                })
                .await
                .map(drop),
            #[cfg(feature = "local-bridge")]
            Self::DavDelete => runner
                .state
                .delete_resource_and_push(
                    DavResourceKind::Calendar,
                    SPACE.to_string(),
                    format!("{RESOURCE}.ics"),
                    DavIfMatch::Any,
                )
                .await
                .map(drop),
        }
    }

    fn visible_title(self) -> Option<&'static str> {
        match self {
            Self::Create => Some("SUMMARY:Created"),
            Self::Delete => None,
            #[cfg(feature = "local-bridge")]
            Self::DavPut => Some("SUMMARY:Replaced"),
            #[cfg(feature = "local-bridge")]
            Self::DavDelete => None,
        }
    }
}

#[tokio::test]
async fn interrupted_local_write_leaves_nothing_behind() {
    for &edit in LocalEdit::ALL {
        for table in WRITTEN_TABLES {
            let context = format!("{edit:?} interrupted at {table}");
            let (runner, path) = offline_runner().await;
            if !matches!(edit, LocalEdit::Create) {
                upsert_title(&runner, "Original").await.unwrap();
            }
            let before = written_rows(&runner);
            let queued_before = runner.state.cache.list_queued_operations().unwrap().len();

            interrupt_writes_to(&runner, table);
            let error = edit.run(&runner).await.expect_err(&context);
            assert_rows_unchanged(&runner, &before, &context);
            assert_interrupted(&error, &context);

            resume_writes(&runner);
            edit.run(&runner).await.expect(&context);
            assert_eq!(
                runner.state.cache.list_queued_operations().unwrap().len(),
                queued_before + 1,
                "{context}"
            );
            let visible = visible_payloads(&runner).await;
            match edit.visible_title() {
                Some(title) => {
                    assert_eq!(visible.len(), 1, "{context}");
                    assert!(visible[0].contains(title), "{context}");
                }
                None => assert!(visible.is_empty(), "{context}"),
            }
            remove_cache(runner, path);
        }
    }
}

/// Every edit must build on the one before it. Two edits that read the same head
/// would turn one person's typing into a conflict.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_local_edits_form_one_chain() {
    let (runner, path) = offline_runner().await;
    let edits = (0..12)
        .map(|index| {
            let runner = runner.clone();
            tokio::spawn(async move { upsert_title(&runner, &format!("Edit {index}")).await })
        })
        .collect::<Vec<_>>();
    for edit in edits {
        edit.await.unwrap().unwrap();
    }
    assert_eq!(visible_payloads(&runner).await.len(), 1);
    let mut parent = None;
    for envelope in runner.state.cache.list_queued_operations().unwrap() {
        let PimOperationV1::Upsert(upsert) =
            PimOperationV1::decode(&envelope.open(&[9; 32]).unwrap()).unwrap()
        else {
            panic!("upsert")
        };
        assert_eq!(upsert.dependencies, Vec::from_iter(parent));
        parent = Some(envelope.client_op_id);
    }
    remove_cache(runner, path);
}

fn remote_envelope(kind: EnvelopeKind, plaintext: &[u8]) -> OperationEnvelopeV1 {
    OperationEnvelopeV1::seal_xchacha(
        OperationSealContext {
            space_id: SPACE,
            stream_id: RESOURCE,
            client_op_id: Uuid::new_v4(),
            author_device_id: Uuid::from_u128(45),
            key_epoch: 1,
            envelope_kind: kind,
        },
        plaintext,
        &[9; 32],
        &SigningKey::from_bytes(&[8; 32]),
    )
    .unwrap()
}

fn remote_upsert(title: &str) -> (OperationEnvelopeV1, PimOperationV1) {
    let operation = PimOperationV1::Upsert(PimUpsertV1 {
        schema_version: CURRENT_PIM_SCHEMA_VERSION,
        resource_kind: PimResourceKind::Task,
        resource_id: RESOURCE,
        dependencies: Vec::new(),
        fields: BTreeMap::from([
            ("title".into(), PimValue::Text(title.into())),
            ("dtstamp".into(), PimValue::Text("20260823T120000Z".into())),
        ]),
        raw_projection: Vec::new(),
    });
    let envelope = remote_envelope(EnvelopeKind::Operation, &operation.encode().unwrap());
    (envelope, operation)
}

#[tokio::test]
async fn interrupted_remote_operation_leaves_nothing_behind() {
    let (envelope, operation) = remote_upsert("Remote");
    for table in WRITTEN_TABLES {
        if table == "operation_outbox" {
            continue;
        }
        let (runner, path) = offline_runner().await;
        interrupt_writes_to(&runner, table);
        let error = runner
            .state
            .apply_pim_operation(SPACE, 5, &envelope, operation.clone())
            .await
            .expect_err(table);
        assert_rows_unchanged(&runner, &Vec::new(), table);
        assert_interrupted(&error, table);

        resume_writes(&runner);
        runner
            .state
            .apply_pim_operation(SPACE, 5, &envelope, operation.clone())
            .await
            .unwrap();
        assert_eq!(visible_payloads(&runner).await.len(), 1, "{table}");
        remove_cache(runner, path);
    }
}

#[tokio::test]
async fn interrupted_snapshot_leaves_nothing_behind() {
    let projection = format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VTODO\r\nUID:{RESOURCE}\r\nDTSTAMP:20260823T120000Z\r\nSUMMARY:Snapshot\r\nEND:VTODO\r\nEND:VCALENDAR\r\n"
    );
    let snapshot = PimSnapshotV2 {
        schema_version: PimSnapshotV2::SCHEMA_VERSION,
        covers_through_space_seq: 4,
        resource_kind: PimResourceKind::Task,
        resource_id: RESOURCE,
        branches: vec![PimSnapshotBranchV2 {
            projection_resource_id: format!("{RESOURCE}.ics"),
            head_operation_id: Uuid::from_u128(46),
            deleted: false,
            materialized_projection: projection.into_bytes(),
        }],
    };
    let envelope = remote_envelope(EnvelopeKind::Snapshot, &snapshot.encode().unwrap());
    for table in WRITTEN_TABLES {
        if table == "operation_outbox" {
            continue;
        }
        let (runner, path) = offline_runner().await;
        interrupt_writes_to(&runner, table);
        let error = runner
            .state
            .apply_pim_snapshot(SPACE, 5, &envelope, snapshot.clone())
            .await
            .expect_err(table);
        assert_rows_unchanged(&runner, &Vec::new(), table);
        assert_interrupted(&error, table);

        resume_writes(&runner);
        runner
            .state
            .apply_pim_snapshot(SPACE, 5, &envelope, snapshot.clone())
            .await
            .unwrap();
        assert_eq!(visible_payloads(&runner).await.len(), 1, "{table}");
        remove_cache(runner, path);
    }
}

#[tokio::test]
async fn redelivered_operation_restores_a_missing_projection() {
    let (runner, path) = offline_runner().await;
    let (envelope, operation) = remote_upsert("Redelivered");
    runner
        .state
        .apply_pim_operation(SPACE, 5, &envelope, operation.clone())
        .await
        .unwrap();
    let complete = visible_payloads(&runner).await;
    assert_eq!(complete.len(), 1);
    runner
        .state
        .cache
        .write(|tx| Ok(tx.execute_batch("DELETE FROM calendars; DELETE FROM resource_heads;")?))
        .unwrap();
    assert!(visible_payloads(&runner).await.is_empty());

    // An older position must not replace the stored one.
    runner
        .state
        .apply_pim_operation(SPACE, 3, &envelope, operation)
        .await
        .unwrap();
    assert_eq!(visible_payloads(&runner).await, complete);
    let branches = runner.list_materialized_pim_branches(SPACE).await.unwrap();
    assert_eq!(branches.len(), 1);
    assert_eq!(branches[0].head_operation_id, envelope.client_op_id);
    let stored = runner
        .state
        .cache
        .load_operation_state(&SPACE.to_string(), envelope.client_op_id)
        .unwrap()
        .unwrap();
    assert_eq!(stored.space_seq, 5);
    remove_cache(runner, path);
}
