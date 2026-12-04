use reqwest::Client;
use serde::{Serialize, de::DeserializeOwned};
use std::time::Duration;

use crate::local_bridge_runner::cloud::{
    CloudError, check_response, decode_msgpack as decode_msgpack_typed, refresh_failure, request_failure,
    with_operation,
};

use super::types::{MobileRefreshRequest, MobileRefreshResponse};

pub(super) const MSGPACK_CONTENT_TYPE: &str = "application/msgpack";
const MOBILE_HTTP_CONNECT_TIMEOUT_SECS: u64 = 5;
const MOBILE_HTTP_REQUEST_TIMEOUT_SECS: u64 = 20;

pub(super) fn mobile_http_client() -> Result<Client, String> {
    mobile_http_client_builder()
        .build()
        .map_err(|error| format!("failed to build HTTP client: {error}"))
}

pub(super) fn endpoint(base: &str, path: &str) -> String {
    format!(
        "{}/{}",
        base.trim_end_matches('/'),
        path.trim_start_matches('/')
    )
}

pub(super) fn encode_msgpack<T: Serialize>(value: &T) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    value
        .serialize(
            &mut rmp_serde::Serializer::new(&mut bytes)
                .with_struct_map()
                .with_human_readable(),
        )
        .map_err(|error| error.to_string())?;
    Ok(bytes)
}

pub(super) async fn decode_msgpack<T: DeserializeOwned>(
    response: reqwest::Response,
) -> Result<T, String> {
    let bytes = response.bytes().await.map_err(|error| error.to_string())?;
    let mut deserializer =
        rmp_serde::Deserializer::new(bytes.as_ref()).with_human_readable();
    T::deserialize(&mut deserializer).map_err(|error| error.to_string())
}

type Rotated = Option<(String, String)>;

/// Turns a non-success response into the shared typed error, keeping the status
/// in the text. Callers find the type with `downcast_ref::<CloudError>()`.
async fn checked(response: reqwest::Response) -> anyhow::Result<reqwest::Response> {
    let status = response.status();
    check_response(response)
        .await
        .map_err(|error| with_operation(error, &status.to_string()))
}

fn session_ended(error: &anyhow::Error) -> bool {
    matches!(
        error.downcast_ref::<CloudError>(),
        Some(CloudError::SessionEnded)
    )
}

/// The text of an error for the layers that only carry strings: no URL, no ids.
pub(super) fn ui_error(error: anyhow::Error) -> String {
    error.to_string()
}

async fn rotate_tokens(
    http: &Client,
    cloud_base_url: &str,
    refresh_token: &str,
) -> anyhow::Result<(String, String)> {
    let rotation_request_id = super::state::mobile_refresh_rotation_request_id(refresh_token)
        .await
        .map_err(anyhow::Error::msg)?;
    let body = encode_msgpack(&MobileRefreshRequest {
        refresh_token: refresh_token.to_string(),
        rotation_request_id: rotation_request_id.to_string(),
    })
    .map_err(anyhow::Error::msg)?;
    let response = http
        .post(endpoint(cloud_base_url, "/auth/refresh"))
        .header(reqwest::header::CONTENT_TYPE, MSGPACK_CONTENT_TYPE)
        .header(reqwest::header::ACCEPT, MSGPACK_CONTENT_TYPE)
        .body(body)
        .send()
        .await
        .map_err(|error| request_failure(error, "auth refresh"))?;
    let status = response.status();
    let response = check_response(response)
        .await
        .map_err(|error| with_operation(refresh_failure(error), &status.to_string()))?;
    let refreshed: MobileRefreshResponse = decode_msgpack_typed(response).await?;
    super::state::persist_mobile_rotated_credentials(
        refresh_token,
        &refreshed.access_token,
        &refreshed.refresh_token,
    )
    .await
    .map_err(anyhow::Error::msg)?;
    Ok((refreshed.access_token, refreshed.refresh_token))
}

#[cfg(test)]
pub(super) async fn refresh_mobile_tokens(
    cloud_base_url: &str,
    refresh_token: &str,
) -> Result<(String, String), String> {
    let http = mobile_http_client()?;
    rotate_tokens(&http, cloud_base_url, refresh_token)
        .await
        .map_err(ui_error)
}

/// Sends a request and, if the server ends the session with a Kamori 401,
/// rotates the refresh token once and sends it again.
async fn send_with_auth_refresh(
    cloud_base_url: &str,
    access_token: &str,
    refresh_token: Option<&str>,
    build: impl Fn(&Client, &str) -> reqwest::RequestBuilder,
) -> anyhow::Result<(reqwest::Response, Rotated)> {
    let http = mobile_http_client().map_err(anyhow::Error::msg)?;
    let first = build(&http, access_token)
        .send()
        .await
        .map_err(|error| request_failure(error, "request"))?;
    match checked(first).await {
        Ok(response) => Ok((response, None)),
        Err(error) if session_ended(&error) => {
            let Some(refresh_token) = refresh_token else {
                return Err(error.context("request unauthorized and refresh token is unavailable"));
            };
            let (new_access_token, new_refresh_token) =
                rotate_tokens(&http, cloud_base_url, refresh_token).await?;
            let retried = build(&http, &new_access_token)
                .send()
                .await
                .map_err(|error| request_failure(error, "request"))?;
            Ok((
                checked(retried).await?,
                Some((new_access_token, new_refresh_token)),
            ))
        }
        Err(error) => Err(error),
    }
}

pub(super) async fn post_msgpack_with_auth_refresh<T>(
    cloud_base_url: &str,
    path: &str,
    body: Vec<u8>,
    access_token: &str,
    refresh_token: Option<&str>,
) -> anyhow::Result<(T, Rotated)>
where
    T: DeserializeOwned,
{
    let (response, rotated) =
        send_with_auth_refresh(cloud_base_url, access_token, refresh_token, |http, token| {
            http.post(endpoint(cloud_base_url, path))
                .bearer_auth(token)
                .header(reqwest::header::CONTENT_TYPE, MSGPACK_CONTENT_TYPE)
                .header(reqwest::header::ACCEPT, MSGPACK_CONTENT_TYPE)
                .body(body.clone())
        })
        .await?;
    Ok((decode_msgpack_typed(response).await?, rotated))
}

pub(super) async fn get_msgpack_with_auth_refresh<T>(
    cloud_base_url: &str,
    path: &str,
    access_token: &str,
    refresh_token: Option<&str>,
) -> anyhow::Result<(T, Rotated)>
where
    T: DeserializeOwned,
{
    let (response, rotated) =
        send_with_auth_refresh(cloud_base_url, access_token, refresh_token, |http, token| {
            http.get(endpoint(cloud_base_url, path))
                .bearer_auth(token)
                .header(reqwest::header::ACCEPT, MSGPACK_CONTENT_TYPE)
        })
        .await?;
    Ok((decode_msgpack_typed(response).await?, rotated))
}

pub(super) async fn delete_msgpack_with_auth_refresh<T>(
    cloud_base_url: &str,
    path: &str,
    access_token: &str,
    refresh_token: Option<&str>,
) -> anyhow::Result<(T, Rotated)>
where
    T: DeserializeOwned,
{
    let (response, rotated) =
        send_with_auth_refresh(cloud_base_url, access_token, refresh_token, |http, token| {
            http.delete(endpoint(cloud_base_url, path))
                .bearer_auth(token)
                .header(reqwest::header::ACCEPT, MSGPACK_CONTENT_TYPE)
        })
        .await?;
    Ok((decode_msgpack_typed(response).await?, rotated))
}

fn mobile_http_client_builder() -> reqwest::ClientBuilder {
    crate::native_http::client_builder()
        .connect_timeout(Duration::from_secs(MOBILE_HTTP_CONNECT_TIMEOUT_SECS))
        .timeout(Duration::from_secs(MOBILE_HTTP_REQUEST_TIMEOUT_SECS))
}

#[cfg(test)]
mod tls_tests {
    #[tokio::test]
    async fn mobile_factory_verifies_synthetic_ca_and_hostname() {
        crate::native_http::tests::assert_https_policy(super::mobile_http_client_builder).await;
    }
}

#[cfg(test)]
mod error_tests {
    use super::*;
    use crate::local_bridge_runner::cloud::test_server::{Reply, Server};

    async fn lease() -> crate::frb_generated::RustOpaque<super::super::MobileSessionLease> {
        let lease = super::super::mobile_new_session_lease();
        super::super::mobile_acquire_session_lease(lease.clone()).await;
        lease
    }

    type Answer = std::collections::BTreeMap<String, serde_json::Value>;

    fn html() -> Reply {
        Reply::new(200, "text/html", b"<html>wifi</html>".to_vec())
    }

    #[tokio::test]
    async fn direct_transport_treats_a_foreign_answer_as_temporary() {
        let _lease = lease().await;
        let server = Server::start(|request| match request.path.as_str() {
            "/auth/refresh" => html(),
            "/portal" => html(),
            _ => Reply::kamori_error(401, "unauthenticated"),
        });
        let get = get_msgpack_with_auth_refresh::<Answer>(
            &server.endpoint, "/portal", "A0", None,
        )
        .await
        .unwrap_err();
        let post = post_msgpack_with_auth_refresh::<Answer>(
            &server.endpoint, "/portal", vec![1], "A0", None,
        )
        .await
        .unwrap_err();
        for error in [get, post] {
            assert!(matches!(
                error.downcast_ref::<CloudError>(),
                Some(CloudError::Unavailable)
            ));
        }

        // A portal answering the refresh must not consume or change the rotation.
        super::super::state::set_mobile_refresh_token(Some("T0".into())).await;
        let attempt = super::super::state::mobile_refresh_rotation_request_id("T0").await.unwrap();
        let error = get_msgpack_with_auth_refresh::<Answer>(
            &server.endpoint, "/spaces", "A0", Some("T0"),
        )
        .await
        .unwrap_err();
        assert!(matches!(
            error.downcast_ref::<CloudError>(),
            Some(CloudError::Unavailable)
        ));
        assert_eq!(server.count("/auth/refresh"), 1);
        assert_eq!(
            super::super::state::MOBILE_REFRESH_TOKEN.lock().await.as_deref(),
            Some("T0")
        );
        assert_eq!(
            super::super::state::mobile_refresh_rotation_request_id("T0").await.unwrap(),
            attempt
        );
        super::super::state::set_mobile_refresh_token(None).await;
    }

    /// The refusal is about the refresh, not about what the caller asked for.
    #[tokio::test]
    async fn direct_transport_treats_a_refused_refresh_as_temporary() {
        let _lease = lease().await;
        for (status, code) in [(400, "invalid_request"), (403, "forbidden")] {
            let server = Server::start(move |request| match request.path.as_str() {
                "/auth/refresh" => Reply::kamori_error(status, code),
                _ => Reply::kamori_error(401, "unauthenticated"),
            });
            super::super::state::set_mobile_refresh_token(Some("T0".into())).await;
            let attempt = super::super::state::mobile_refresh_rotation_request_id("T0").await.unwrap();
            let get = get_msgpack_with_auth_refresh::<Answer>(
                &server.endpoint, "/spaces", "A0", Some("T0"),
            )
            .await
            .unwrap_err();
            let post = post_msgpack_with_auth_refresh::<Answer>(
                &server.endpoint, "/devices", vec![1], "A0", Some("T0"),
            )
            .await
            .unwrap_err();
            for error in [get, post] {
                assert!(
                    matches!(
                        error.downcast_ref::<CloudError>(),
                        Some(CloudError::Unavailable)
                    ),
                    "{status}: {error:?}"
                );
            }
            assert_eq!(server.count("/auth/refresh"), 2);
            assert_eq!(
                super::super::state::MOBILE_REFRESH_TOKEN.lock().await.as_deref(),
                Some("T0")
            );
            assert_eq!(
                super::super::state::mobile_refresh_rotation_request_id("T0").await.unwrap(),
                attempt
            );
            super::super::state::set_mobile_refresh_token(None).await;
        }
    }

    #[tokio::test]
    async fn direct_transport_tells_a_refused_connection_from_a_server_answer() {
        let closed = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            format!("http://{}", listener.local_addr().unwrap())
        };
        let error = get_msgpack_with_auth_refresh::<Answer>(&closed, "/spaces", "A0", None)
            .await
            .unwrap_err();
        assert!(matches!(
            error.downcast_ref::<CloudError>(),
            Some(CloudError::Offline)
        ));
        assert!(!format!("{error}").contains("127.0.0.1"), "{error}");
    }

    #[tokio::test]
    async fn direct_transport_reads_the_error_code_like_the_sync_client() {
        let server = Server::start(|request| match request.path.as_str() {
            "/refused" => Reply::kamori_error(403, "space_trashed"),
            "/portal" => Reply::new(403, "text/html", b"<html>wifi</html>".to_vec()),
            _ => Reply::kamori_error(401, "unauthenticated"),
        });
        let get = |path: &'static str| {
            get_msgpack_with_auth_refresh::<Answer>(&server.endpoint, path, "A0", None)
        };
        let refused = get("/refused").await.unwrap_err();
        assert!(refused.to_string().contains("403 Forbidden"), "{refused}");
        assert!(matches!(
            refused.downcast_ref::<CloudError>(),
            Some(CloudError::Refused { status: 403, code }) if code == "space_trashed"
        ));
        let portal = get("/portal").await.unwrap_err();
        assert!(matches!(
            portal.downcast_ref::<CloudError>(),
            Some(CloudError::Unavailable)
        ));
    }
}
