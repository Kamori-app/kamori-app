use reqwest::{Client, StatusCode};
use serde::{Serialize, de::DeserializeOwned};
use std::time::Duration;

use super::types::{MobileRefreshRequest, MobileRefreshResponse};

pub(super) const MSGPACK_CONTENT_TYPE: &str = "application/msgpack";
const MOBILE_HTTP_CONNECT_TIMEOUT_SECS: u64 = 5;
const MOBILE_HTTP_REQUEST_TIMEOUT_SECS: u64 = 20;

pub(super) fn mobile_http_client() -> Result<Client, String> {
    mobile_http_client_builder()
        .build()
        .map_err(|error| format!("failed to build HTTP client: {error}"))
}

/// Turns a non-success response into the shared typed error, keeping the status
/// in the text for the callers that read it.
async fn checked(response: reqwest::Response) -> Result<reqwest::Response, String> {
    let status = response.status();
    crate::local_bridge_runner::cloud::check_response(response)
        .await
        .map_err(|error| format!("{status}: {error}"))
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

pub(super) async fn refresh_mobile_tokens(
    cloud_base_url: &str,
    refresh_token: &str,
) -> Result<(String, String), String> {
    let http = mobile_http_client()?;
    let rotation_request_id =
        super::state::mobile_refresh_rotation_request_id(refresh_token).await?;
    let body = encode_msgpack(&MobileRefreshRequest {
        refresh_token: refresh_token.to_string(),
        rotation_request_id: rotation_request_id.to_string(),
    })?;
    let response = http
        .post(endpoint(cloud_base_url, "/auth/refresh"))
        .header(reqwest::header::CONTENT_TYPE, MSGPACK_CONTENT_TYPE)
        .header(reqwest::header::ACCEPT, MSGPACK_CONTENT_TYPE)
        .body(body)
        .send()
        .await
        .map_err(|error| error.to_string())?;
    let response = checked(response).await?;
    let refreshed: MobileRefreshResponse = decode_msgpack(response).await?;
    super::state::persist_mobile_rotated_credentials(
        refresh_token,
        &refreshed.access_token,
        &refreshed.refresh_token,
    )
    .await?;
    Ok((refreshed.access_token, refreshed.refresh_token))
}

pub(super) async fn post_msgpack_with_auth_refresh<T>(
    cloud_base_url: &str,
    path: &str,
    body: Vec<u8>,
    access_token: &str,
    refresh_token: Option<&str>,
) -> Result<(T, Option<(String, String)>), String>
where
    T: DeserializeOwned,
{
    let http = mobile_http_client()?;
    let response = http
        .post(endpoint(cloud_base_url, path))
        .bearer_auth(access_token)
        .header(reqwest::header::CONTENT_TYPE, MSGPACK_CONTENT_TYPE)
        .header(reqwest::header::ACCEPT, MSGPACK_CONTENT_TYPE)
        .body(body.clone())
        .send()
        .await
        .map_err(|error| error.to_string())?;
    if response.status() == StatusCode::UNAUTHORIZED {
        let Some(refresh_token) = refresh_token else {
            return Err("request unauthorized and refresh token is unavailable".to_string());
        };
        let (new_access_token, new_refresh_token) =
            refresh_mobile_tokens(cloud_base_url, refresh_token).await?;
        let retried = http
            .post(endpoint(cloud_base_url, path))
            .bearer_auth(&new_access_token)
            .header(reqwest::header::CONTENT_TYPE, MSGPACK_CONTENT_TYPE)
            .header(reqwest::header::ACCEPT, MSGPACK_CONTENT_TYPE)
            .body(body)
            .send()
            .await
            .map_err(|error| error.to_string())?;
        let retried = checked(retried).await?;
        let payload: T = decode_msgpack(retried).await?;
        return Ok((payload, Some((new_access_token, new_refresh_token))));
    }

    let response = checked(response).await?;
    let payload: T = decode_msgpack(response).await?;
    Ok((payload, None))
}

pub(super) async fn get_msgpack_with_auth_refresh<T>(
    cloud_base_url: &str,
    path: &str,
    access_token: &str,
    refresh_token: Option<&str>,
) -> Result<(T, Option<(String, String)>), String>
where
    T: DeserializeOwned,
{
    let http = mobile_http_client()?;
    let response = http
        .get(endpoint(cloud_base_url, path))
        .bearer_auth(access_token)
        .header(reqwest::header::ACCEPT, MSGPACK_CONTENT_TYPE)
        .send()
        .await
        .map_err(|error| error.to_string())?;
    if response.status() == StatusCode::UNAUTHORIZED {
        let Some(refresh_token) = refresh_token else {
            return Err("request unauthorized and refresh token is unavailable".to_string());
        };
        let (new_access_token, new_refresh_token) =
            refresh_mobile_tokens(cloud_base_url, refresh_token).await?;
        let retried = http
            .get(endpoint(cloud_base_url, path))
            .bearer_auth(&new_access_token)
            .header(reqwest::header::ACCEPT, MSGPACK_CONTENT_TYPE)
            .send()
            .await
            .map_err(|error| error.to_string())?;
        let retried = checked(retried).await?;
        return Ok((
            decode_msgpack(retried).await?,
            Some((new_access_token, new_refresh_token)),
        ));
    }

    let response = checked(response).await?;
    Ok((decode_msgpack(response).await?, None))
}

pub(super) async fn delete_msgpack_with_auth_refresh<T>(
    cloud_base_url: &str,
    path: &str,
    access_token: &str,
    refresh_token: Option<&str>,
) -> Result<(T, Option<(String, String)>), String>
where
    T: DeserializeOwned,
{
    let http = mobile_http_client()?;
    let response = http
        .delete(endpoint(cloud_base_url, path))
        .bearer_auth(access_token)
        .header(reqwest::header::ACCEPT, MSGPACK_CONTENT_TYPE)
        .send()
        .await
        .map_err(|error| error.to_string())?;
    if response.status() == StatusCode::UNAUTHORIZED {
        let Some(refresh_token) = refresh_token else {
            return Err("request unauthorized and refresh token is unavailable".to_string());
        };
        let (new_access_token, new_refresh_token) =
            refresh_mobile_tokens(cloud_base_url, refresh_token).await?;
        let retried = http
            .delete(endpoint(cloud_base_url, path))
            .bearer_auth(&new_access_token)
            .header(reqwest::header::ACCEPT, MSGPACK_CONTENT_TYPE)
            .send()
            .await
            .map_err(|error| error.to_string())?;
        let retried = checked(retried).await?;
        return Ok((
            decode_msgpack(retried).await?,
            Some((new_access_token, new_refresh_token)),
        ));
    }

    let response = checked(response).await?;
    Ok((decode_msgpack(response).await?, None))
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

    #[tokio::test]
    async fn direct_transport_reads_the_error_code_like_the_sync_client() {
        let server = Server::start(|request| match request.path.as_str() {
            "/refused" => Reply::kamori_error(403, "space_trashed"),
            "/portal" => Reply::new(403, "text/html", b"<html>wifi</html>".to_vec()),
            _ => Reply::kamori_error(401, "unauthenticated"),
        });
        let get = |path: &'static str| {
            get_msgpack_with_auth_refresh::<serde_json::Value>(&server.endpoint, path, "A0", None)
        };
        let refused = get("/refused").await.unwrap_err();
        assert!(refused.contains("403 Forbidden") && refused.contains("space_trashed"));
        let portal = get("/portal").await.unwrap_err();
        assert!(portal.contains("temporarily unavailable"), "{portal}");
        assert!(!portal.contains("refused"), "{portal}");
    }
}
