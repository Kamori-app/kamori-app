#![cfg(all(feature = "local-bridge", feature = "http-reqwest"))]
// An external test cannot reach the crate-private `open_connection`. Every direct
// open here happens after the bridge has already opened its database.
#![allow(clippy::disallowed_methods)]

use crypto_core_lib::operation_envelope::OperationEnvelopeV1;
use crypto_core_lib::pim::{PimOperationV1, PimResourceKind, PimValue};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crypto_core_lib::local_bridge_runner::{
    LocalBridgeConfig, LocalBridgeRunner, LocalDeviceIdentity,
};
use reqwest::{
    Client, Method, Response, StatusCode,
    header::{ALLOW, CONTENT_TYPE, ETAG, IF_MATCH, IF_NONE_MATCH, LOCATION, WWW_AUTHENTICATE},
    redirect::Policy,
};
use uuid::Uuid;

const DAV_USERNAME: &str = "kamori-dav";
const DAV_PASSWORD: &str = "local-only-test-secret";
const CALENDAR_V1: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:event-1\r\nSUMMARY:Initial\r\nDTSTART:20260817T120000Z\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
const CALENDAR_V2: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:event-1\r\nSUMMARY:Updated\r\nDTSTART:20260817T120000Z\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
const CALENDAR_V3: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:event-1\r\nSUMMARY:Concurrent\r\nDTSTART:20260817T120000Z\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
const CONTACT: &str =
    "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:contact-1\r\nFN:Ada Lovelace\r\nEND:VCARD\r\n";

struct TestBridge {
    runner: LocalBridgeRunner,
    client: Client,
    base_url: String,
    space_id: Uuid,
    database_path: PathBuf,
}

impl TestBridge {
    async fn start() -> Self {
        let database_path = temporary_database_path();
        let space_id = Uuid::new_v4();
        let config = LocalBridgeConfig::new(
            database_path.clone(),
            "http://127.0.0.1:9",
            "offline-test-access-token",
        )
        .with_bind_addr("127.0.0.1:0".parse().expect("loopback address"))
        .with_device_identity(LocalDeviceIdentity {
            device_id: Uuid::new_v4(),
            signing_private_key: [7_u8; 32],
        })
        .with_dav_credentials(DAV_USERNAME, DAV_PASSWORD);
        let runner = LocalBridgeRunner::new(config).expect("create local bridge");
        runner
            .register_collection_key_epoch(space_id.to_string(), 1, [11_u8; 32])
            .await;
        runner.start().await.expect("start local DAV bridge");
        let address = runner.local_addr().await.expect("listener address");
        assert_ne!(address.port(), 0, "the OS must allocate an ephemeral port");
        let client = Client::builder()
            .redirect(Policy::none())
            .build()
            .expect("build HTTP client");
        Self {
            runner,
            client,
            base_url: format!("http://{address}"),
            space_id,
            database_path,
        }
    }

    fn request(&self, method: &str, path: &str) -> reqwest::RequestBuilder {
        self.client
            .request(dav_method(method), format!("{}{path}", self.base_url))
            .basic_auth(DAV_USERNAME, Some(DAV_PASSWORD))
    }

    async fn send(&self, method: &str, path: &str) -> Response {
        self.request(method, path)
            .send()
            .await
            .expect("send DAV request")
    }

    async fn stop(self) {
        self.runner.stop().await.expect("stop local DAV bridge");
        assert!(self.runner.local_addr().await.is_none());
        cleanup_database(&self.database_path);
    }
}

#[tokio::test]
async fn enforces_loopback_authentication_and_supported_methods() {
    let missing_credentials_path = temporary_database_path();
    let missing_credentials = LocalBridgeRunner::new(
        LocalBridgeConfig::new(
            missing_credentials_path.clone(),
            "http://127.0.0.1:9",
            "test-token",
        )
        .with_bind_addr("127.0.0.1:0".parse().expect("loopback address")),
    )
    .expect("create bridge without credentials");
    assert!(missing_credentials.start().await.is_err());
    cleanup_database(&missing_credentials_path);

    let public_bind_path = temporary_database_path();
    let public_bind = LocalBridgeRunner::new(
        LocalBridgeConfig::new(public_bind_path.clone(), "http://127.0.0.1:9", "test-token")
            .with_bind_addr("0.0.0.0:0".parse().expect("public address"))
            .with_dav_credentials(DAV_USERNAME, DAV_PASSWORD),
    )
    .expect("create bridge with public bind");
    assert!(public_bind.start().await.is_err());
    cleanup_database(&public_bind_path);

    let bridge = TestBridge::start().await;
    assert_eq!(bridge.runner.bind_addr().port(), 0);

    let unauthenticated = bridge
        .client
        .request(dav_method("OPTIONS"), format!("{}/", bridge.base_url))
        .send()
        .await
        .expect("send unauthenticated request");
    assert_eq!(unauthenticated.status(), StatusCode::UNAUTHORIZED);
    assert!(
        unauthenticated
            .headers()
            .get(WWW_AUTHENTICATE)
            .expect("auth challenge")
            .to_str()
            .expect("valid challenge")
            .contains("Kamori local DAV")
    );

    let wrong_password = bridge
        .client
        .request(dav_method("OPTIONS"), format!("{}/", bridge.base_url))
        .basic_auth(DAV_USERNAME, Some("wrong"))
        .send()
        .await
        .expect("send wrong-password request");
    assert_eq!(wrong_password.status(), StatusCode::UNAUTHORIZED);

    let options = bridge.send("OPTIONS", "/").await;
    assert_eq!(options.status(), StatusCode::NO_CONTENT);
    let allow = options
        .headers()
        .get(ALLOW)
        .expect("Allow header")
        .to_str()
        .expect("valid Allow header");
    assert!(allow.contains("PROPFIND"));
    assert!(allow.contains("DELETE"));
    let dav = options
        .headers()
        .get("dav")
        .expect("DAV capability header")
        .to_str()
        .expect("valid DAV header");
    assert!(dav.contains("calendar-access"));
    assert!(dav.contains("addressbook"));
    assert!(dav.contains("sync-collection"));

    for method in ["MKCOL", "MKCALENDAR", "PROPPATCH"] {
        assert_eq!(
            bridge.send(method, "/caldav/").await.status(),
            StatusCode::FORBIDDEN
        );
    }
    assert_eq!(
        bridge.send("PATCH", "/").await.status(),
        StatusCode::METHOD_NOT_ALLOWED
    );

    bridge.stop().await;
}

#[tokio::test]
async fn discovers_principal_homes_and_registered_collections() {
    let bridge = TestBridge::start().await;

    for (well_known, home) in [
        ("/.well-known/caldav", "/caldav/"),
        ("/.well-known/carddav", "/carddav/"),
    ] {
        let response = bridge.send("GET", well_known).await;
        assert_eq!(response.status(), StatusCode::MOVED_PERMANENTLY);
        assert_eq!(
            response
                .headers()
                .get(LOCATION)
                .expect("redirect location")
                .to_str()
                .expect("valid location"),
            home
        );
    }

    let root = propfind(&bridge, "/", "0").await;
    assert!(root.contains("/principals/kamori/"));
    let principal = propfind(&bridge, "/principals/kamori/", "0").await;
    assert!(principal.contains("/caldav/"));
    assert!(principal.contains("/carddav/"));

    for home in ["/caldav/", "/carddav/"] {
        let body = propfind(&bridge, home, "1").await;
        assert!(body.contains(&bridge.space_id.to_string()));
    }

    let collection = propfind(&bridge, &format!("/caldav/{}/", bridge.space_id), "0").await;
    assert!(collection.contains("calendar-query"));
    assert!(collection.contains("sync-token"));

    let invalid_depth = bridge
        .request("PROPFIND", "/")
        .header("depth", "infinity")
        .send()
        .await
        .expect("send invalid Depth request");
    assert_eq!(invalid_depth.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        bridge
            .send("PROPFIND", &format!("/caldav/{}/", Uuid::new_v4()))
            .await
            .status(),
        StatusCode::NOT_FOUND
    );

    bridge.stop().await;
}

#[tokio::test]
async fn applies_calendar_preconditions_reports_and_sync_tombstones() {
    let bridge = TestBridge::start().await;
    let collection_path = format!("/caldav/{}/", bridge.space_id);
    let resource_path = format!("{collection_path}event-1.ics");

    let oversized = bridge
        .request("PUT", &resource_path)
        .body(vec![b'x'; 1024 * 1024 + 1])
        .send()
        .await
        .expect("send oversized resource");
    assert_eq!(oversized.status(), StatusCode::PAYLOAD_TOO_LARGE);

    let impossible_update = bridge
        .request("PUT", &resource_path)
        .header(IF_MATCH, "\"missing\"")
        .body(CALENDAR_V1)
        .send()
        .await
        .expect("send update for absent resource");
    assert_eq!(impossible_update.status(), StatusCode::PRECONDITION_FAILED);

    let invalid = bridge
        .request("PUT", &resource_path)
        .body("not a calendar")
        .send()
        .await
        .expect("send invalid calendar");
    assert_eq!(invalid.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);

    let created = bridge
        .request("PUT", &resource_path)
        .header(IF_NONE_MATCH, "*")
        .body(CALENDAR_V1)
        .send()
        .await
        .expect("create calendar resource");
    assert_eq!(created.status(), StatusCode::CREATED);
    let first_etag = header_string(&created, ETAG);

    let get = bridge.send("GET", &resource_path).await;
    assert_eq!(get.status(), StatusCode::OK);
    assert_eq!(header_string(&get, ETAG), first_etag);
    assert!(header_string(&get, CONTENT_TYPE).starts_with("text/calendar"));
    assert_eq!(get.text().await.expect("calendar body"), CALENDAR_V1);

    let head = bridge.send("HEAD", &resource_path).await;
    assert_eq!(head.status(), StatusCode::OK);
    assert_eq!(header_string(&head, ETAG), first_etag);
    assert!(head.bytes().await.expect("HEAD body").is_empty());

    let duplicate_create = bridge
        .request("PUT", &resource_path)
        .header(IF_NONE_MATCH, "*")
        .body(CALENDAR_V2)
        .send()
        .await
        .expect("repeat create");
    assert_eq!(duplicate_create.status(), StatusCode::PRECONDITION_FAILED);

    let unguarded_update = bridge
        .request("PUT", &resource_path)
        .body(CALENDAR_V2)
        .send()
        .await
        .expect("send unguarded update");
    assert_eq!(unguarded_update.status(), StatusCode::PRECONDITION_REQUIRED);
    let stale_update = bridge
        .request("PUT", &resource_path)
        .header(IF_MATCH, "\"stale\"")
        .body(CALENDAR_V2)
        .send()
        .await
        .expect("send stale update");
    assert_eq!(stale_update.status(), StatusCode::PRECONDITION_FAILED);

    let sync_before_update = sync_report(&bridge, &collection_path, None).await;
    assert!(sync_before_update.0.contains("event-1.ics"));

    let updated = bridge
        .request("PUT", &resource_path)
        .header(IF_MATCH, first_etag.as_str())
        .body(CALENDAR_V2)
        .send()
        .await
        .expect("update calendar resource");
    assert_eq!(updated.status(), StatusCode::NO_CONTENT);
    let second_etag = header_string(&updated, ETAG);
    assert_ne!(second_etag, first_etag);

    let query = bridge
        .request("REPORT", &collection_path)
        .body(
            r#"<c:calendar-query xmlns:c="urn:ietf:params:xml:ns:caldav" xmlns:d="DAV:"><d:prop><d:getetag/><c:calendar-data/></d:prop></c:calendar-query>"#,
        )
        .send()
        .await
        .expect("calendar query");
    assert_eq!(query.status(), StatusCode::MULTI_STATUS);
    assert!(
        query
            .text()
            .await
            .expect("query body")
            .contains("SUMMARY:Updated")
    );

    let multiget = bridge
        .request("REPORT", &collection_path)
        .body(format!(
            r#"<c:calendar-multiget xmlns:c="urn:ietf:params:xml:ns:caldav" xmlns:d="DAV:"><d:href>{resource_path}</d:href><d:href>{collection_path}missing.ics</d:href></c:calendar-multiget>"#
        ))
        .send()
        .await
        .expect("calendar multiget");
    assert_eq!(multiget.status(), StatusCode::MULTI_STATUS);
    let multiget_body = multiget.text().await.expect("multiget body");
    assert!(multiget_body.contains("SUMMARY:Updated"));
    assert!(multiget_body.contains("missing.ics"));
    assert!(multiget_body.contains("404 Not Found"));

    let sync_after_update =
        sync_report(&bridge, &collection_path, Some(&sync_before_update.1)).await;
    assert!(sync_after_update.0.contains("event-1.ics"));
    assert_ne!(sync_after_update.1, sync_before_update.1);

    let unguarded_delete = bridge.send("DELETE", &resource_path).await;
    assert_eq!(unguarded_delete.status(), StatusCode::PRECONDITION_REQUIRED);
    let stale_delete = bridge
        .request("DELETE", &resource_path)
        .header(IF_MATCH, "\"stale\"")
        .send()
        .await
        .expect("send stale delete");
    assert_eq!(stale_delete.status(), StatusCode::PRECONDITION_FAILED);
    let deleted = bridge
        .request("DELETE", &resource_path)
        .header(IF_MATCH, second_etag.as_str())
        .send()
        .await
        .expect("delete calendar resource");
    assert_eq!(deleted.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        bridge.send("GET", &resource_path).await.status(),
        StatusCode::NOT_FOUND
    );

    let sync_after_delete =
        sync_report(&bridge, &collection_path, Some(&sync_after_update.1)).await;
    assert!(sync_after_delete.0.contains("event-1.ics"));
    assert!(sync_after_delete.0.contains("404 Not Found"));

    let invalid_token = sync_report_response(
        &bridge,
        &collection_path,
        Some("http://kamori.app/ns/sync/caldav/not-this-collection/1"),
    )
    .await;
    assert_eq!(invalid_token.status(), StatusCode::CONFLICT);
    assert!(
        invalid_token
            .text()
            .await
            .expect("invalid-token body")
            .contains("valid-sync-token")
    );

    bridge.stop().await;
}

#[tokio::test]
async fn serializes_concurrent_writes_against_the_same_etag() {
    let bridge = TestBridge::start().await;
    let resource_path = format!("/caldav/{}/event-1.ics", bridge.space_id);
    let created = bridge
        .request("PUT", &resource_path)
        .header(IF_NONE_MATCH, "*")
        .body(CALENDAR_V1)
        .send()
        .await
        .expect("create calendar resource");
    assert_eq!(created.status(), StatusCode::CREATED);
    let etag = header_string(&created, ETAG);

    let first = bridge
        .request("PUT", &resource_path)
        .header(IF_MATCH, etag.as_str())
        .body(CALENDAR_V2)
        .send();
    let second = bridge
        .request("PUT", &resource_path)
        .header(IF_MATCH, etag.as_str())
        .body(CALENDAR_V3)
        .send();
    let (first, second) = tokio::join!(first, second);
    let statuses = [
        first.expect("first concurrent response").status(),
        second.expect("second concurrent response").status(),
    ];
    assert_eq!(
        statuses
            .iter()
            .filter(|status| **status == StatusCode::NO_CONTENT)
            .count(),
        1
    );
    assert_eq!(
        statuses
            .iter()
            .filter(|status| **status == StatusCode::PRECONDITION_FAILED)
            .count(),
        1
    );

    bridge.stop().await;
}

#[tokio::test]
async fn projects_carddav_resources_and_reports() {
    let bridge = TestBridge::start().await;
    let collection_path = format!("/carddav/{}/", bridge.space_id);
    let resource_path = format!("{collection_path}contact-1.vcf");

    let created = bridge
        .request("PUT", &resource_path)
        .header(IF_NONE_MATCH, "*")
        .body(CONTACT)
        .send()
        .await
        .expect("create contact");
    assert_eq!(created.status(), StatusCode::CREATED);

    let get = bridge.send("GET", &resource_path).await;
    assert_eq!(get.status(), StatusCode::OK);
    assert!(header_string(&get, CONTENT_TYPE).starts_with("text/vcard"));
    assert_eq!(get.text().await.expect("vCard body"), CONTACT);

    for report in [
        r#"<card:addressbook-query xmlns:card="urn:ietf:params:xml:ns:carddav" xmlns:d="DAV:"><d:prop><d:getetag/><card:address-data/></d:prop></card:addressbook-query>"#.to_string(),
        format!(r#"<card:addressbook-multiget xmlns:card="urn:ietf:params:xml:ns:carddav" xmlns:d="DAV:"><d:href>{resource_path}</d:href></card:addressbook-multiget>"#),
    ] {
        let response = bridge
            .request("REPORT", &collection_path)
            .body(report)
            .send()
            .await
            .expect("send CardDAV report");
        assert_eq!(response.status(), StatusCode::MULTI_STATUS);
        assert!(
            response
                .text()
                .await
                .expect("CardDAV report body")
                .contains("FN:Ada Lovelace")
        );
    }

    bridge.stop().await;
}

async fn propfind(bridge: &TestBridge, path: &str, depth: &str) -> String {
    let response = bridge
        .request("PROPFIND", path)
        .header("depth", depth)
        .body(r#"<d:propfind xmlns:d="DAV:"><d:allprop/></d:propfind>"#)
        .send()
        .await
        .expect("send PROPFIND");
    assert_eq!(response.status(), StatusCode::MULTI_STATUS);
    assert!(header_string(&response, CONTENT_TYPE).starts_with("application/xml"));
    response.text().await.expect("PROPFIND body")
}

async fn sync_report(
    bridge: &TestBridge,
    collection_path: &str,
    token: Option<&str>,
) -> (String, String) {
    let response = sync_report_response(bridge, collection_path, token).await;
    assert_eq!(response.status(), StatusCode::MULTI_STATUS);
    let body = response.text().await.expect("sync report body");
    let token = xml_element(&body, "d:sync-token").expect("sync token in response");
    (body, token)
}

async fn sync_report_response(
    bridge: &TestBridge,
    collection_path: &str,
    token: Option<&str>,
) -> Response {
    let token = token.unwrap_or_default();
    bridge
        .request("REPORT", collection_path)
        .body(format!(
            r#"<d:sync-collection xmlns:d="DAV:"><d:sync-token>{token}</d:sync-token><d:sync-level>1</d:sync-level><d:prop><d:getetag/></d:prop></d:sync-collection>"#
        ))
        .send()
        .await
        .expect("send sync-collection REPORT")
}

fn xml_element(xml: &str, name: &str) -> Option<String> {
    let start_marker = format!("<{name}>");
    let end_marker = format!("</{name}>");
    let start = xml.find(&start_marker)? + start_marker.len();
    let end = xml[start..].find(&end_marker)? + start;
    Some(xml[start..end].to_string())
}

fn header_string(response: &Response, name: reqwest::header::HeaderName) -> String {
    response
        .headers()
        .get(name)
        .expect("response header")
        .to_str()
        .expect("valid response header")
        .to_string()
}

fn dav_method(name: &str) -> Method {
    Method::from_bytes(name.as_bytes()).expect("valid DAV method")
}

fn temporary_database_path() -> PathBuf {
    std::env::temp_dir().join(format!("kamori-dav-conformance-{}.sqlite3", Uuid::new_v4()))
}

fn cleanup_database(database_path: &Path) {
    for suffix in ["", "-wal", "-shm"] {
        let candidate = PathBuf::from(format!("{}{suffix}", database_path.display()));
        if let Err(error) = std::fs::remove_file(&candidate) {
            assert_eq!(
                error.kind(),
                std::io::ErrorKind::NotFound,
                "remove test database {}: {error}",
                candidate.display()
            );
        }
    }
}

fn queued_operations(bridge: &TestBridge) -> Vec<OperationEnvelopeV1> {
    let connection = rusqlite::Connection::open(&bridge.database_path).unwrap();
    let mut statement = connection
        .prepare("SELECT envelope FROM operation_outbox ORDER BY rowid")
        .unwrap();
    statement
        .query_map([], |row| row.get::<_, Vec<u8>>(0))
        .unwrap()
        .map(|row| rmp_serde::from_slice(&row.unwrap()).unwrap())
        .collect()
}

#[tokio::test]
async fn preserves_first_party_streams_and_kinds_through_conditional_dav_writes() {
    let bridge = TestBridge::start().await;
    for (kind, route, suffix) in [
        (PimResourceKind::Task, "caldav", "ics"),
        (PimResourceKind::CalendarEvent, "caldav", "ics"),
        (PimResourceKind::Contact, "carddav", "vcf"),
    ] {
        let stream = Uuid::new_v4();
        let mut fields = BTreeMap::from([("title".into(), PimValue::Text("Original".into()))]);
        if kind == PimResourceKind::CalendarEvent {
            fields.insert(
                "starts_at".into(),
                PimValue::Record(BTreeMap::from([
                    ("kind".into(), "utc".into()),
                    ("utc".into(), "20261015T120000Z".into()),
                ])),
            );
        }
        let original = bridge
            .runner
            .upsert_pim_item(bridge.space_id, stream, kind, fields)
            .await
            .unwrap();
        let path = format!("/{route}/{}/{stream}.{suffix}", bridge.space_id);
        let get = bridge.send("GET", &path).await;
        assert_eq!(get.status(), StatusCode::OK);
        let etag = header_string(&get, ETAG);
        let updated_payload = get.text().await.unwrap().replace("Original", "Edited");
        let before = queued_operations(&bridge).len();
        let update = bridge
            .request("PUT", &path)
            .header(IF_MATCH, &etag)
            .body(updated_payload.clone())
            .send()
            .await
            .unwrap();
        assert_eq!(
            update.status(),
            StatusCode::NO_CONTENT,
            "first-party {kind:?} update"
        );
        let next_etag = header_string(&update, ETAG);
        assert_eq!(
            bridge.send("GET", &path).await.text().await.unwrap(),
            updated_payload
        );
        let queued = queued_operations(&bridge);
        assert_eq!(queued.len(), before + 1);
        let child = queued.last().unwrap();
        assert_eq!(child.stream_id, stream);
        let PimOperationV1::Upsert(value) =
            PimOperationV1::decode(&child.open(&[11; 32]).unwrap()).unwrap()
        else {
            panic!("upsert")
        };
        assert_eq!(value.dependencies, vec![original]);
        assert_eq!(value.resource_kind, kind);
        let retry = bridge
            .request("PUT", &path)
            .header(IF_MATCH, &etag)
            .body(updated_payload)
            .send()
            .await
            .unwrap();
        assert_eq!(retry.status(), StatusCode::PRECONDITION_FAILED);
        assert_eq!(queued_operations(&bridge), queued);
        let deleted = bridge
            .request("DELETE", &path)
            .header(IF_MATCH, next_etag)
            .send()
            .await
            .unwrap();
        assert_eq!(deleted.status(), StatusCode::NO_CONTENT);
        assert_eq!(
            bridge.send("GET", &path).await.status(),
            StatusCode::NOT_FOUND
        );
        let deleted = queued_operations(&bridge).pop().unwrap();
        assert_eq!(deleted.stream_id, stream);
        let PimOperationV1::Delete(value) =
            PimOperationV1::decode(&deleted.open(&[11; 32]).unwrap()).unwrap()
        else {
            panic!("delete")
        };
        assert_eq!(value.dependencies, vec![child.client_op_id]);
        assert_eq!(value.resource_kind, kind);
    }
    bridge.stop().await;
}

#[tokio::test]
async fn rejects_broken_heads_without_persisting_invalid_outbox_operations() {
    for (method, damage) in ["PUT", "DELETE"]
        .into_iter()
        .flat_map(|method| ["missing", "cross-stream", "cycle"].map(|damage| (method, damage)))
    {
        let bridge = TestBridge::start().await;
        let stream = Uuid::new_v4();
        bridge
            .runner
            .upsert_pim_item(
                bridge.space_id,
                stream,
                PimResourceKind::Task,
                BTreeMap::from([("title".into(), PimValue::Text("Original".into()))]),
            )
            .await
            .unwrap();
        bridge
            .runner
            .upsert_pim_item(
                bridge.space_id,
                stream,
                PimResourceKind::Task,
                BTreeMap::from([("title".into(), PimValue::Text("Original".into()))]),
            )
            .await
            .unwrap();
        let path = format!("/caldav/{}/{stream}.ics", bridge.space_id);
        let get = bridge.send("GET", &path).await;
        let etag = header_string(&get, ETAG);
        let payload = get.text().await.unwrap();
        let before = queued_operations(&bridge);
        let connection = rusqlite::Connection::open(&bridge.database_path).unwrap();
        match damage {
            "missing" => {
                connection
                    .execute("DELETE FROM operation_states", [])
                    .unwrap();
            }
            "cross-stream" => {
                connection.execute("UPDATE operation_states SET stream_id = ?1 WHERE parent_operation_id IS NULL", [Uuid::new_v4().to_string()]).unwrap();
            }
            "cycle" => {
                connection
                    .execute(
                        "UPDATE operation_states SET parent_operation_id = client_op_id",
                        [],
                    )
                    .unwrap();
            }
            _ => unreachable!(),
        }
        drop(connection);
        let response = bridge
            .request(method, &path)
            .header(IF_MATCH, etag)
            .body(payload.clone())
            .send()
            .await
            .unwrap();
        assert!(response.status().is_server_error());
        assert_eq!(
            queued_operations(&bridge),
            before,
            "rejected {method} must leave outbox unchanged"
        );
        assert_eq!(
            bridge.send("GET", &path).await.text().await.unwrap(),
            payload
        );
        bridge.stop().await;
    }
}

#[tokio::test]
async fn recreates_a_deleted_first_party_href_in_its_existing_stream() {
    let bridge = TestBridge::start().await;
    let stream = Uuid::new_v4();
    bridge
        .runner
        .upsert_pim_item(
            bridge.space_id,
            stream,
            PimResourceKind::Task,
            BTreeMap::from([("title".into(), PimValue::Text("Original".into()))]),
        )
        .await
        .unwrap();
    let path = format!("/caldav/{}/{stream}.ics", bridge.space_id);
    let get = bridge.send("GET", &path).await;
    let etag = header_string(&get, ETAG);
    let payload = get.text().await.unwrap();
    assert_eq!(
        bridge
            .request("DELETE", &path)
            .header(IF_MATCH, etag)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NO_CONTENT
    );
    let tombstone = queued_operations(&bridge).pop().unwrap();
    let recreated = bridge
        .request("PUT", &path)
        .header(IF_NONE_MATCH, "*")
        .body(payload.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(recreated.status(), StatusCode::CREATED);
    assert_eq!(
        bridge.send("GET", &path).await.text().await.unwrap(),
        payload
    );
    let child = queued_operations(&bridge).pop().unwrap();
    assert_eq!(child.stream_id, stream);
    let PimOperationV1::Upsert(value) =
        PimOperationV1::decode(&child.open(&[11; 32]).unwrap()).unwrap()
    else {
        panic!("upsert")
    };
    assert_eq!(value.resource_kind, PimResourceKind::Task);
    assert_eq!(value.dependencies, vec![tombstone.client_op_id]);
    bridge.stop().await;
}

fn persisted_dav_rows(
    bridge: &TestBridge,
) -> BTreeMap<&'static str, Vec<Vec<rusqlite::types::Value>>> {
    let connection = rusqlite::Connection::open(&bridge.database_path).unwrap();
    [
        "operation_outbox",
        "operation_states",
        "resource_heads",
        "calendars",
        "dav_changes",
    ]
    .into_iter()
    .map(|table| {
        let mut statement = connection
            .prepare(&format!("SELECT * FROM {table} ORDER BY rowid"))
            .unwrap();
        let columns = statement.column_count();
        let rows = statement
            .query_map([], |row| {
                (0..columns)
                    .map(|index| row.get(index))
                    .collect::<rusqlite::Result<Vec<rusqlite::types::Value>>>()
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        (table, rows)
    })
    .collect()
}

async fn assert_rejects_unselected_sibling(method: &str, damage: &str) {
    let bridge = TestBridge::start().await;
    let stream = Uuid::new_v4();
    let root = bridge
        .runner
        .upsert_pim_item(
            bridge.space_id,
            stream,
            PimResourceKind::Task,
            BTreeMap::from([("title".into(), PimValue::Text("Original".into()))]),
        )
        .await
        .unwrap();
    let selected = bridge
        .runner
        .upsert_pim_item(
            bridge.space_id,
            stream,
            PimResourceKind::Task,
            BTreeMap::from([("title".into(), PimValue::Text("Selected".into()))]),
        )
        .await
        .unwrap();
    // A larger sibling id leaves the existing selected branch at the canonical href.
    let sibling = Uuid::from_u128(u128::MAX);
    let sibling_href = format!("{stream}.conflict-{sibling}.ics");
    let connection = rusqlite::Connection::open(&bridge.database_path).unwrap();
    connection.execute(
            "INSERT INTO operation_states (collection_id, client_op_id, stream_id, logical_resource_id, materialized_resource_id, resource_kind, payload, deleted, space_seq, parent_operation_id, seed_projection_resource_id)
             SELECT collection_id, ?1, stream_id, logical_resource_id, ?2, resource_kind, payload, deleted, space_seq, ?3, NULL FROM operation_states WHERE client_op_id = ?4",
            rusqlite::params![sibling.to_string(), sibling_href, root.to_string(), selected.to_string()],
        ).unwrap();
    connection.execute(
            "INSERT INTO calendars SELECT collection_id, ?1, ical, etag, updated_at_ms FROM calendars WHERE resource_id = ?2",
            rusqlite::params![sibling_href, format!("{stream}.ics")],
        ).unwrap();
    connection
        .execute(
            "INSERT INTO resource_heads VALUES (?1, ?2, ?3)",
            rusqlite::params![
                bridge.space_id.to_string(),
                sibling_href,
                sibling.to_string()
            ],
        )
        .unwrap();
    match damage {
        "missing-parent" => {
            connection
                .execute(
                    "UPDATE operation_states SET parent_operation_id = ?1 WHERE client_op_id = ?2",
                    rusqlite::params![Uuid::new_v4().to_string(), sibling.to_string()],
                )
                .unwrap();
        }
        "cycle" => {
            connection.execute("UPDATE operation_states SET parent_operation_id = client_op_id WHERE client_op_id = ?1", [sibling.to_string()]).unwrap();
        }
        "seed-on-child" => {
            connection.execute("UPDATE operation_states SET seed_projection_resource_id = materialized_resource_id WHERE client_op_id = ?1", [sibling.to_string()]).unwrap();
        }
        _ => unreachable!(),
    }
    drop(connection);
    let selected_path = format!("/caldav/{}/{stream}.ics", bridge.space_id);
    let sibling_path = format!("/caldav/{}/{sibling_href}", bridge.space_id);
    assert_eq!(
        bridge.send("GET", &sibling_path).await.status(),
        StatusCode::OK
    );
    let get = bridge.send("GET", &selected_path).await;
    assert_eq!(get.status(), StatusCode::OK);
    let etag = header_string(&get, ETAG);
    let payload = get.text().await.unwrap();
    let before = persisted_dav_rows(&bridge);
    let response = bridge
        .request(method, &selected_path)
        .header(IF_MATCH, etag)
        .body(payload.replace("Selected", "Edited"))
        .send()
        .await
        .unwrap();
    assert!(response.status().is_server_error());
    let after = persisted_dav_rows(&bridge);
    assert_eq!(
        after["operation_outbox"].len(),
        before["operation_outbox"].len(),
        "{method} with unselected {damage} sibling must leave outbox unchanged"
    );
    assert_eq!(
        after, before,
        "rejected {method} must preserve every persisted graph/projection row"
    );
    assert_eq!(
        bridge
            .send("GET", &selected_path)
            .await
            .text()
            .await
            .unwrap(),
        payload
    );
    assert_eq!(
        bridge.send("GET", &sibling_path).await.status(),
        StatusCode::OK
    );
    bridge.stop().await;
}

#[tokio::test]
async fn rejects_unselected_sibling_missing_parent_on_put_without_persistence() {
    assert_rejects_unselected_sibling("PUT", "missing-parent").await;
}

#[tokio::test]
async fn rejects_unselected_sibling_cycle_on_put_without_persistence() {
    assert_rejects_unselected_sibling("PUT", "cycle").await;
}

#[tokio::test]
async fn rejects_unselected_sibling_seed_misuse_on_put_without_persistence() {
    assert_rejects_unselected_sibling("PUT", "seed-on-child").await;
}

#[tokio::test]
async fn rejects_unselected_sibling_missing_parent_on_delete_without_persistence() {
    assert_rejects_unselected_sibling("DELETE", "missing-parent").await;
}

#[tokio::test]
async fn rejects_unselected_sibling_cycle_on_delete_without_persistence() {
    assert_rejects_unselected_sibling("DELETE", "cycle").await;
}

#[tokio::test]
async fn rejects_unselected_sibling_seed_misuse_on_delete_without_persistence() {
    assert_rejects_unselected_sibling("DELETE", "seed-on-child").await;
}

#[path = "support/pim_corpus.rs"]
mod pim_corpus;

#[tokio::test]
async fn imported_corpus_survives_first_party_edits_and_dav_with_one_linear_outbox() {
    let bridge = TestBridge::start().await;
    for (fixture, source) in pim_corpus::corpus() {
        let route = if fixture.kind == PimResourceKind::Contact {
            "carddav"
        } else {
            "caldav"
        };
        let path = format!("/{route}/{}/{}", bridge.space_id, fixture.file);
        let before = queued_operations(&bridge).len();
        let response = bridge
            .request("PUT", &path)
            .header(IF_NONE_MATCH, "*")
            .body(source.clone())
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED, "{}", fixture.file);
        let root = queued_operations(&bridge).last().unwrap().clone();
        assert_eq!(queued_operations(&bridge).len(), before + 1);
        let stream = root.stream_id;
        let imported = bridge.send("GET", &path).await;
        assert_eq!(imported.status(), StatusCode::OK);
        assert_eq!(imported.text().await.unwrap(), source);
        let branches = bridge
            .runner
            .list_materialized_pim_branches(bridge.space_id)
            .await
            .unwrap();
        let branch = branches
            .iter()
            .find(|branch| branch.logical_resource_id == stream)
            .unwrap();
        assert_eq!(branch.projection_resource_id, fixture.file);
        assert_eq!(branch.head_operation_id, root.client_op_id);
        pim_corpus::assert_fields(&fixture, branch.payload.as_deref().unwrap());

        let edit_id = bridge
            .runner
            .upsert_pim_branch(
                bridge.space_id,
                stream,
                fixture.file.clone(),
                root.client_op_id,
                fixture.kind,
                pim_corpus::edit_fields("First-party title", "First-party note"),
            )
            .await
            .unwrap();
        let edited = bridge.send("GET", &path).await;
        assert_eq!(edited.status(), StatusCode::OK);
        let etag = header_string(&edited, ETAG);
        let edited = edited.text().await.unwrap();
        let timestamp =
            crypto_core_lib::pim::projection_property(&edited, fixture.kind, "DTSTAMP").unwrap();
        if fixture.kind != PimResourceKind::Contact {
            assert!(
                timestamp
                    .as_ref()
                    .is_some_and(|value| value.ends_with('Z') && value.len() == 16)
            );
        }
        let without_timestamp = |payload: &str| match &timestamp {
            Some(value) => payload.replace(&format!("DTSTAMP:{value}\r\n"), ""),
            None => payload.to_string(),
        };
        pim_corpus::assert_partial_edit(
            &fixture,
            &source,
            &without_timestamp(&edited),
            "First-party title",
            "First-party note",
        );
        let dav_edit = edited.replace("First-party title", "DAV title");
        let response = bridge
            .request("PUT", &path)
            .header(IF_MATCH, &etag)
            .body(dav_edit.clone())
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        let received = bridge.send("GET", &path).await;
        assert_eq!(received.status(), StatusCode::OK);
        let received = received.text().await.unwrap();
        assert_eq!(received, dav_edit);
        pim_corpus::assert_partial_edit(
            &fixture,
            &source,
            &without_timestamp(&received),
            "DAV title",
            "First-party note",
        );
        let queued = queued_operations(&bridge);
        assert_eq!(queued.len(), before + 3);
        let chain = &queued[before..];
        assert_eq!(chain[1].client_op_id, edit_id);
        for (index, envelope) in chain.iter().enumerate() {
            assert_eq!(envelope.space_id, bridge.space_id);
            assert_eq!(envelope.stream_id, stream);
            let PimOperationV1::Upsert(upsert) =
                PimOperationV1::decode(&envelope.open(&[11; 32]).unwrap()).unwrap()
            else {
                panic!("upsert");
            };
            assert_eq!(upsert.resource_id, stream);
            assert_eq!(upsert.resource_kind, fixture.kind);
            let parents = if index == 0 {
                vec![]
            } else {
                vec![chain[index - 1].client_op_id]
            };
            assert_eq!(upsert.dependencies, parents);
            if index == 1 {
                assert!(
                    upsert.raw_projection.is_empty(),
                    "first-party edit must remain field-level"
                );
                let mut expected = pim_corpus::edit_fields("First-party title", "First-party note");
                if let Some(timestamp) = &timestamp {
                    expected.insert("dtstamp".into(), PimValue::Text(timestamp.clone()));
                }
                assert_eq!(upsert.fields, expected);
            }
        }
        let branches = bridge
            .runner
            .list_materialized_pim_branches(bridge.space_id)
            .await
            .unwrap();
        let matching: Vec<_> = branches
            .iter()
            .filter(|branch| branch.logical_resource_id == stream)
            .collect();
        assert_eq!(matching.len(), 1, "no duplicated/orphan branch");
        assert_eq!(matching[0].projection_resource_id, fixture.file);
        assert_eq!(matching[0].head_operation_id, chain[2].client_op_id);
        assert!(!matching[0].deleted && !matching[0].conflict);
        assert_eq!(matching[0].payload.as_deref(), Some(received.as_str()));
        let stale = bridge
            .request("PUT", &path)
            .header(IF_MATCH, &etag)
            .body(dav_edit)
            .send()
            .await
            .unwrap();
        assert_eq!(stale.status(), StatusCode::PRECONDITION_FAILED);
        assert_eq!(
            queued_operations(&bridge),
            queued,
            "rejected retry must not queue an orphan operation"
        );
        let connection = rusqlite::Connection::open(&bridge.database_path).unwrap();
        let states: i64 = connection
            .query_row(
                "SELECT count(*) FROM operation_states WHERE collection_id = ?1 AND stream_id = ?2",
                rusqlite::params![bridge.space_id.to_string(), stream.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            states, 3,
            "every accepted edit has exactly one materialized state"
        );
        drop(connection);
        let deleted_id = bridge
            .runner
            .delete_pim_branch(
                bridge.space_id,
                stream,
                fixture.file.clone(),
                chain[2].client_op_id,
                fixture.kind,
            )
            .await
            .unwrap();
        assert_eq!(
            bridge.send("GET", &path).await.status(),
            StatusCode::NOT_FOUND
        );
        let branches = bridge
            .runner
            .list_materialized_pim_branches(bridge.space_id)
            .await
            .unwrap();
        let tombstone = branches
            .iter()
            .find(|branch| branch.logical_resource_id == stream)
            .unwrap();
        assert!(tombstone.deleted);
        assert_eq!(
            tombstone.projection_resource_id, fixture.file,
            "native delete must retain the imported href"
        );
        assert_eq!(tombstone.head_operation_id, deleted_id);
        let queued = queued_operations(&bridge);
        assert_eq!(queued.len(), before + 4);
        let deleted = queued.last().unwrap();
        assert_eq!(deleted.stream_id, stream);
        assert_eq!(deleted.client_op_id, deleted_id);
        let PimOperationV1::Delete(operation) =
            PimOperationV1::decode(&deleted.open(&[11; 32]).unwrap()).unwrap()
        else {
            panic!("delete");
        };
        assert_eq!(operation.dependencies, vec![chain[2].client_op_id]);
        assert_eq!(
            operation.projection_resource_id.as_deref(),
            Some(fixture.file.as_str())
        );
    }
    bridge.stop().await;
}
