//! MessagePack client for the signed security-space operation API.

use anyhow::{Context, Result, anyhow};
use bytes::Bytes;
use reqwest::{Client, StatusCode, Url};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{sync::Arc, time::Duration};
use tokio::sync::{Mutex, RwLock};
use uuid::Uuid;

use crate::operation_envelope::OperationEnvelopeV1;

const MSGPACK_CONTENT_TYPE: &str = "application/msgpack";
const HTTP_CONNECT_TIMEOUT_SECS: u64 = 5;
const HTTP_REQUEST_TIMEOUT_SECS: u64 = 20;

type CredentialRotationSink = dyn Fn(&str, &str, &str) -> Result<()> + Send + Sync;
type CredentialRotationAttemptSource = dyn Fn(&str) -> Result<Uuid> + Send + Sync;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct CloudStoredOperation {
    pub(crate) space_seq: u64,
    pub(crate) received_at_unix_ms: i64,
    pub(crate) envelope: OperationEnvelopeV1,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct CloudSpaceDevice {
    pub(crate) device_id: Uuid,
    #[serde(with = "serde_bytes")]
    pub(crate) signing_public_key: Vec<u8>,
}

#[derive(Debug, Clone)]
pub(crate) struct CloudOperationsPage {
    pub(crate) operations: Vec<CloudStoredOperation>,
    pub(crate) next_cursor: u64,
}

#[derive(Clone)]
pub(crate) struct CloudSyncClient {
    base_url: String,
    tokens: Arc<RwLock<CloudAuthTokens>>,
    refresh_lock: Arc<Mutex<()>>,
    http: Client,
    rotation_attempt_source: Arc<CredentialRotationAttemptSource>,
    rotation_sink: Arc<CredentialRotationSink>,
}

impl CloudSyncClient {
    pub(crate) fn new(
        base_url: String,
        access_token: String,
        refresh_token: Option<String>,
        rotation_attempt_source: Arc<CredentialRotationAttemptSource>,
        rotation_sink: Arc<CredentialRotationSink>,
    ) -> Result<Self> {
        let http = cloud_http_client_builder()
            .build()
            .context("build cloud sync HTTP client")?;
        Ok(Self {
            base_url,
            tokens: Arc::new(RwLock::new(CloudAuthTokens {
                access_token,
                refresh_token,
            })),
            refresh_lock: Arc::new(Mutex::new(())),
            http,
            rotation_attempt_source,
            rotation_sink,
        })
    }

    fn endpoint(&self, path: &str) -> String {
        format!(
            "{}/{}",
            self.base_url.trim_end_matches('/'),
            path.trim_start_matches('/')
        )
    }

    pub(crate) async fn fetch_operations(
        &self,
        space_id: Uuid,
        since: u64,
    ) -> Result<CloudOperationsPage> {
        let mut url = Url::parse(&self.endpoint("/operations")).context("build operations URL")?;
        url.query_pairs_mut()
            .append_pair("space_id", &space_id.to_string())
            .append_pair("since", &since.to_string())
            .append_pair("limit", "1000");
        let response = self
            .send_with_access_retry(
                move |access_token| {
                    self.http
                        .get(url.clone())
                        .header(reqwest::header::ACCEPT, MSGPACK_CONTENT_TYPE)
                        .bearer_auth(access_token)
                },
                "cloud operations fetch",
            )
            .await?;
        let response: CloudListOperationsResponse = decode_msgpack(response).await?;
        Ok(CloudOperationsPage {
            operations: response.operations,
            next_cursor: response.next_cursor,
        })
    }

    pub(crate) async fn fetch_space_devices(
        &self,
        space_id: Uuid,
    ) -> Result<Vec<CloudSpaceDevice>> {
        let url = self.endpoint(&format!("/spaces/{space_id}/devices"));
        let response = self
            .send_with_access_retry(
                move |access_token| {
                    self.http
                        .get(&url)
                        .header(reqwest::header::ACCEPT, MSGPACK_CONTENT_TYPE)
                        .bearer_auth(access_token)
                },
                "cloud space device directory fetch",
            )
            .await?;
        Ok(decode_msgpack::<CloudListSpaceDevicesResponse>(response)
            .await?
            .devices)
    }

    pub(crate) async fn append_operation(&self, envelope: &OperationEnvelopeV1) -> Result<u64> {
        let url = self.endpoint("/operations");
        let body = Bytes::from(encode_msgpack(&CloudAppendOperationRequest { envelope })?);
        let response = self
            .send_with_access_retry(
                move |access_token| {
                    self.http
                        .post(&url)
                        .bearer_auth(access_token)
                        .header(reqwest::header::CONTENT_TYPE, MSGPACK_CONTENT_TYPE)
                        .header(reqwest::header::ACCEPT, MSGPACK_CONTENT_TYPE)
                        .body(body.clone())
                },
                "cloud operation append",
            )
            .await?;
        let payload: CloudAppendOperationResponse = decode_msgpack(response).await?;
        if !payload.accepted {
            return Err(anyhow!("cloud rejected operation"));
        }
        Ok(payload.space_seq)
    }

    pub(crate) async fn current_refresh_token(&self) -> Option<String> {
        self.tokens.read().await.refresh_token.clone()
    }

    pub(crate) async fn current_access_token(&self) -> String {
        self.tokens.read().await.access_token.clone()
    }

    pub(crate) async fn get_msgpack(&self, path: &str) -> Result<Vec<u8>> {
        let url = self.endpoint(path);
        let response = self
            .send_with_access_retry(
                move |access_token| {
                    self.http
                        .get(&url)
                        .header(reqwest::header::ACCEPT, MSGPACK_CONTENT_TYPE)
                        .bearer_auth(access_token)
                },
                "authenticated MessagePack GET",
            )
            .await?;
        Ok(response.bytes().await?.to_vec())
    }

    pub(crate) async fn post_msgpack(&self, path: &str, body: Vec<u8>) -> Result<Vec<u8>> {
        let url = self.endpoint(path);
        let body = Bytes::from(body);
        let response = self
            .send_with_access_retry(
                move |access_token| {
                    self.http
                        .post(&url)
                        .header(reqwest::header::CONTENT_TYPE, MSGPACK_CONTENT_TYPE)
                        .header(reqwest::header::ACCEPT, MSGPACK_CONTENT_TYPE)
                        .bearer_auth(access_token)
                        .body(body.clone())
                },
                "authenticated MessagePack POST",
            )
            .await?;
        Ok(response.bytes().await?.to_vec())
    }

    async fn send_with_access_retry<F>(
        &self,
        build_request: F,
        operation: &str,
    ) -> Result<reqwest::Response>
    where
        F: Fn(&str) -> reqwest::RequestBuilder,
    {
        let access_token = self.tokens.read().await.access_token.clone();
        let response = build_request(&access_token)
            .send()
            .await
            .with_context(|| format!("{operation}: request failed"))?;
        if response.status() != StatusCode::UNAUTHORIZED {
            return response
                .error_for_status()
                .with_context(|| format!("{operation}: non-success status"));
        }
        if !self.try_refresh_tokens().await? {
            return Err(anyhow!("{operation}: unauthorized and refresh failed"));
        }
        let access_token = self.tokens.read().await.access_token.clone();
        build_request(&access_token)
            .send()
            .await
            .with_context(|| format!("{operation}: retry request failed"))?
            .error_for_status()
            .with_context(|| format!("{operation}: retry returned non-success status"))
    }

    async fn try_refresh_tokens(&self) -> Result<bool> {
        let _guard = self.refresh_lock.lock().await;
        let Some((refresh_token, rotation_request_id)) = self
            .begin_current_rotation()
            .await
            .context("persist refresh rotation attempt before request")?
        else {
            return Ok(false);
        };
        let body = encode_msgpack(&CloudRefreshRequest {
            refresh_token: Some(refresh_token.clone()),
            rotation_request_id,
        })?;
        let response = self
            .http
            .post(self.endpoint("/auth/refresh"))
            .header(reqwest::header::CONTENT_TYPE, MSGPACK_CONTENT_TYPE)
            .header(reqwest::header::ACCEPT, MSGPACK_CONTENT_TYPE)
            .body(body)
            .send()
            .await
            .context("request auth refresh failed")?;
        if response.status() == StatusCode::UNAUTHORIZED {
            return Ok(false);
        }
        let payload: CloudRefreshResponse = decode_msgpack(response.error_for_status()?).await?;
        let Some(new_refresh_token) = payload.refresh_token else {
            return Err(anyhow!("body refresh transport returned no refresh token"));
        };
        self.replace_tokens(refresh_token, payload.access_token, new_refresh_token)
            .await
            .context("persist rotated credentials before request retry")?;
        Ok(true)
    }

    /// Takes over a rotation another transport made with the same attempt id. A
    /// pair this client already has, or has moved past, changes nothing.
    pub(crate) async fn adopt_rotated_tokens(
        &self,
        previous: String,
        access: String,
        refresh: String,
    ) -> Result<()> {
        let _guard = self.refresh_lock.lock().await;
        self.replace_tokens(previous, access, refresh).await
    }

    /// Stores the pair that replaced `previous` and switches to it, if `previous`
    /// is still the current token. The caller holds `refresh_lock`.
    async fn replace_tokens(
        &self,
        previous: String,
        access: String,
        refresh: String,
    ) -> Result<()> {
        // The caller may be cancelled here. Once the blocking task has started it
        // finishes, so memory never keeps a token the cache has already replaced:
        // sending the old one again would look like token theft to the server.
        let mut tokens = self.tokens.clone().write_owned().await;
        if tokens.refresh_token.as_ref() != Some(&previous) {
            return Ok(());
        }
        let sink = self.rotation_sink.clone();
        tokio::task::spawn_blocking(move || {
            sink(&previous, &access, &refresh)?;
            tokens.access_token = access;
            tokens.refresh_token = Some(refresh);
            Ok(())
        })
        .await?
    }

    /// Returns the stored attempt id of `refresh`, creating it if needed. Fails for
    /// a token that is not the current one: it may already have been replaced, and
    /// its new id would overwrite the attempt of its successor.
    pub(crate) async fn begin_rotation(&self, refresh: &str) -> Result<Uuid> {
        match self.begin_current_rotation().await? {
            Some((current, request_id)) if current == refresh => Ok(request_id),
            _ => Err(anyhow!("refresh credential is not the current one")),
        }
    }

    /// The blocking task keeps the read guard, so the token cannot be replaced
    /// before its attempt is stored, even if the caller is cancelled.
    async fn begin_current_rotation(&self) -> Result<Option<(String, Uuid)>> {
        let tokens = self.tokens.clone().read_owned().await;
        let attempt_source = self.rotation_attempt_source.clone();
        tokio::task::spawn_blocking(move || {
            let Some(refresh) = tokens.refresh_token.clone() else {
                return Ok(None);
            };
            let request_id = attempt_source(&refresh)?;
            Ok(Some((refresh, request_id)))
        })
        .await?
    }
}

#[derive(Debug, Clone)]
struct CloudAuthTokens {
    access_token: String,
    refresh_token: Option<String>,
}

#[derive(Serialize)]
struct CloudAppendOperationRequest<'a> {
    envelope: &'a OperationEnvelopeV1,
}

#[derive(Deserialize)]
struct CloudAppendOperationResponse {
    accepted: bool,
    #[allow(dead_code)]
    duplicate: bool,
    space_seq: u64,
}

#[derive(Deserialize)]
struct CloudListOperationsResponse {
    operations: Vec<CloudStoredOperation>,
    next_cursor: u64,
}

#[derive(Deserialize)]
struct CloudListSpaceDevicesResponse {
    devices: Vec<CloudSpaceDevice>,
}

#[derive(Serialize)]
struct CloudRefreshRequest {
    refresh_token: Option<String>,
    rotation_request_id: Uuid,
}

#[derive(Deserialize)]
struct CloudRefreshResponse {
    access_token: String,
    refresh_token: Option<String>,
}

fn encode_msgpack<T: Serialize>(value: &T) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    value
        .serialize(
            &mut rmp_serde::Serializer::new(&mut bytes)
                .with_struct_map()
                .with_human_readable(),
        )
        .context("serialize msgpack payload")?;
    Ok(bytes)
}

async fn decode_msgpack<T: DeserializeOwned>(response: reqwest::Response) -> Result<T> {
    let bytes = response.bytes().await.context("read msgpack body bytes")?;
    let mut deserializer = rmp_serde::Deserializer::new(bytes.as_ref()).with_human_readable();
    T::deserialize(&mut deserializer).context("decode msgpack payload")
}

fn cloud_http_client_builder() -> reqwest::ClientBuilder {
    crate::native_http::client_builder()
        .connect_timeout(Duration::from_secs(HTTP_CONNECT_TIMEOUT_SECS))
        .timeout(Duration::from_secs(HTTP_REQUEST_TIMEOUT_SECS))
}

#[cfg(test)]
mod tls_tests {
    #[tokio::test]
    async fn cloud_factory_verifies_synthetic_ca_and_hostname() {
        crate::native_http::tests::assert_https_policy(super::cloud_http_client_builder).await;
    }
}

#[cfg(test)]
mod rotation_tests {
    use super::*;
    use std::{
        io::{Read, Write},
        sync::mpsc,
    };

    #[tokio::test]
    async fn cancelled_caller_still_gets_the_rotated_token_into_memory() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut buffer = [0; 4096];
            while !request.windows(2).any(|bytes| bytes == b"T0") {
                let count = socket.read(&mut buffer).unwrap();
                assert!(count > 0);
                request.extend_from_slice(&buffer[..count]);
            }
            let body = encode_msgpack(&serde_json::json!({
                "access_token": "A1",
                "refresh_token": "T1",
            }))
            .unwrap();
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .unwrap();
            socket.write_all(&body).unwrap();
        });

        let (started, mut sink_started) = tokio::sync::mpsc::unbounded_channel();
        let (release, released) = mpsc::channel();
        let released = std::sync::Mutex::new(released);
        let client = CloudSyncClient::new(
            endpoint,
            "A0".into(),
            Some("T0".into()),
            Arc::new(|_: &str| Ok(Uuid::from_u128(1))),
            Arc::new(move |_: &str, _: &str, _: &str| {
                started.send(())?;
                released.lock().unwrap().recv()?;
                Ok(())
            }),
        )
        .unwrap();
        let caller = tokio::spawn({
            let client = client.clone();
            async move { client.try_refresh_tokens().await }
        });
        sink_started.recv().await.unwrap();
        caller.abort();
        assert!(caller.await.unwrap_err().is_cancelled());
        release.send(()).unwrap();

        assert_eq!(client.current_refresh_token().await.as_deref(), Some("T1"));
        assert_eq!(client.current_access_token().await, "A1");
        server.join().unwrap();
    }

    type Commits = Arc<std::sync::Mutex<Vec<(String, String, String)>>>;

    fn recording_client() -> (CloudSyncClient, Commits) {
        let commits = Commits::default();
        let recorded = commits.clone();
        let client = CloudSyncClient::new(
            "http://127.0.0.1:9".into(),
            "A0".into(),
            Some("T0".into()),
            Arc::new(|_: &str| Ok(Uuid::from_u128(1))),
            Arc::new(move |previous: &str, access: &str, refresh: &str| {
                recorded
                    .lock()
                    .unwrap()
                    .push((previous.into(), access.into(), refresh.into()));
                Ok(())
            }),
        )
        .unwrap();
        (client, commits)
    }

    #[tokio::test]
    async fn adopting_a_known_or_older_pair_changes_nothing() {
        let (client, commits) = recording_client();
        let adopt = |previous: &str, access: &str, refresh: &str| {
            client.adopt_rotated_tokens(previous.into(), access.into(), refresh.into())
        };
        adopt("T0", "A1", "T1").await.unwrap();
        adopt("T0", "A1-repeated", "T1").await.unwrap();
        assert_eq!(client.current_access_token().await, "A1");
        adopt("T1", "A2", "T2").await.unwrap();
        adopt("T0", "A1", "T1").await.unwrap();
        assert_eq!(client.current_refresh_token().await.as_deref(), Some("T2"));
        assert_eq!(client.current_access_token().await, "A2");
        assert_eq!(
            *commits.lock().unwrap(),
            [
                ("T0".into(), "A1".into(), "T1".into()),
                ("T1".into(), "A2".into(), "T2".into())
            ]
        );
    }

    #[tokio::test]
    async fn cancelled_adoption_still_reaches_memory() {
        let (started, mut sink_started) = tokio::sync::mpsc::unbounded_channel();
        let (release, released) = mpsc::channel();
        let released = std::sync::Mutex::new(released);
        let client = CloudSyncClient::new(
            "http://127.0.0.1:9".into(),
            "A0".into(),
            Some("T0".into()),
            Arc::new(|_: &str| Ok(Uuid::from_u128(1))),
            Arc::new(move |_: &str, _: &str, _: &str| {
                started.send(())?;
                released.lock().unwrap().recv()?;
                Ok(())
            }),
        )
        .unwrap();
        let caller = tokio::spawn({
            let client = client.clone();
            async move {
                client
                    .adopt_rotated_tokens("T0".into(), "A1".into(), "T1".into())
                    .await
            }
        });
        sink_started.recv().await.unwrap();
        caller.abort();
        assert!(caller.await.unwrap_err().is_cancelled());
        release.send(()).unwrap();

        assert_eq!(client.current_refresh_token().await.as_deref(), Some("T1"));
        assert_eq!(client.current_access_token().await, "A1");
    }

    #[tokio::test]
    async fn a_replaced_token_gets_no_new_attempt() {
        let (client, _) = recording_client();
        assert_eq!(
            client.begin_rotation("T0").await.unwrap(),
            Uuid::from_u128(1)
        );
        client
            .adopt_rotated_tokens("T0".into(), "A1".into(), "T1".into())
            .await
            .unwrap();
        assert!(client.begin_rotation("T0").await.is_err());
        assert!(client.begin_rotation("T1").await.is_ok());
    }
}
