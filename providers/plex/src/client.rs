use std::time::{Duration, SystemTime};

use reqwest::{Method, StatusCode, redirect::Policy};
use serde::de::DeserializeOwned;
use trakkin_provider_sdk::http::{bounded_body, content_type, retry_after_seconds};
use url::Url;

use crate::{PRODUCT_NAME, model::MediaContainerEnvelope};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_RESPONSE_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Clone)]
pub struct PlexClient {
    http: reqwest::Client,
    public_http: reqwest::Client,
    base_url: Url,
    token: Option<String>,
    client_identifier: String,
}

#[derive(Debug, thiserror::Error)]
pub enum PlexError {
    #[error("Insufficient time to start another Plex request")]
    Deadline,
    #[error("Plex rate limit requires waiting before another request")]
    RateLimited(Option<u64>),
    #[error("Plex server URL must be an HTTP(S) origin without credentials, query, or fragment")]
    InvalidBaseUrl,
    #[error("Plex returned a request path outside the configured server origin")]
    InvalidPath,
    #[error("Plex returned an invalid public image URL")]
    InvalidImageUrl,
    #[error("Plex request failed")]
    Transport(#[source] reqwest::Error),
    #[error("Plex returned HTTP status {0}")]
    Response(StatusCode),
    #[error("Plex returned an invalid JSON response")]
    Decode(#[source] serde_json::Error),
    #[error("Plex returned an invalid XML response")]
    InvalidXml,
    #[error("Plex response exceeds the size limit")]
    ResponseTooLarge,
    #[error("Plex image exceeds the requested size limit")]
    ImageTooLarge,
    #[error("Plex item does not have the requested image")]
    ImageNotFound,
}

impl PlexClient {
    pub fn new(
        base_url: &str,
        token: Option<String>,
        client_identifier: impl Into<String>,
    ) -> Result<Self, PlexError> {
        let base_url = normalize_base_url(base_url)?;
        let http = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .redirect(Policy::none())
            .build()?;
        let public_http = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .redirect(Policy::none())
            .build()?;
        Ok(Self {
            http,
            public_http,
            base_url,
            token,
            client_identifier: client_identifier.into(),
        })
    }

    pub fn base_url(&self) -> &Url {
        &self.base_url
    }

    pub async fn get_container<T: DeserializeOwned>(&self, path: &str) -> Result<T, PlexError> {
        self.get_container_with_query(path, &[]).await
    }

    pub async fn get_container_with_query<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, &str)],
    ) -> Result<T, PlexError> {
        let envelope: MediaContainerEnvelope<T> =
            self.request_json(Method::GET, path, query).await?;
        Ok(envelope.media_container)
    }

    pub async fn get_container_page<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, &str)],
        start: usize,
        size: usize,
    ) -> Result<T, PlexError> {
        let response = send(
            self.request(Method::GET, path)?
                .query(query)
                .header("X-Plex-Container-Start", start)
                .header("X-Plex-Container-Size", size),
        )
        .await?;
        let envelope: MediaContainerEnvelope<T> =
            decode_response(response, MAX_RESPONSE_BYTES).await?;
        Ok(envelope.media_container)
    }

    pub async fn get_json<T: DeserializeOwned>(&self, path: &str) -> Result<T, PlexError> {
        self.request_json(Method::GET, path, &[]).await
    }

    pub async fn get_xml<T: DeserializeOwned>(&self, path: &str) -> Result<T, PlexError> {
        let response = send(
            self.request(Method::GET, path)?
                .header(reqwest::header::ACCEPT, "application/xml"),
        )
        .await?;
        let bytes = bounded_body(response, MAX_RESPONSE_BYTES, PlexError::ResponseTooLarge).await?;
        quick_xml::de::from_reader(bytes.as_slice()).map_err(|_| PlexError::InvalidXml)
    }

    pub async fn request_json<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, &str)],
    ) -> Result<T, PlexError> {
        let response = send(self.request(method, path)?.query(query)).await?;
        decode_response(response, MAX_RESPONSE_BYTES).await
    }

    pub(crate) async fn post_json<T: DeserializeOwned>(
        &self,
        path: &str,
        body: &impl serde::Serialize,
    ) -> Result<T, PlexError> {
        let response = send(self.request(Method::POST, path)?.json(body)).await?;
        decode_response(response, MAX_RESPONSE_BYTES).await
    }

    pub async fn send(&self, method: Method, path: &str) -> Result<(), PlexError> {
        self.send_with_query(method, path, &[]).await
    }

    pub async fn send_with_query(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, &str)],
    ) -> Result<(), PlexError> {
        send(self.request(method, path)?.query(query)).await?;
        Ok(())
    }

    pub async fn get_bytes(
        &self,
        path: &str,
        query: &[(&str, &str)],
        maximum_bytes: u64,
    ) -> Result<(Vec<u8>, String), PlexError> {
        let request = match public_image_url(path)? {
            Some(url) => self
                .public_http
                .get(url)
                .header(reqwest::header::ACCEPT, "image/*"),
            None => self.request(Method::GET, path)?,
        };
        let response = send(request.query(query)).await?;
        let content_type = content_type(response.headers())
            .unwrap_or("application/octet-stream")
            .to_owned();
        let content = bounded_body(response, maximum_bytes, PlexError::ImageTooLarge).await?;
        Ok((content, content_type))
    }

    fn request(&self, method: Method, path: &str) -> Result<reqwest::RequestBuilder, PlexError> {
        let mut url = self
            .base_url
            .join(path.trim_start_matches('/'))
            .map_err(|_| PlexError::InvalidPath)?;
        if url.origin() != self.base_url.origin() {
            return Err(PlexError::InvalidPath);
        }
        remove_plex_token(&mut url);
        let mut request = self
            .http
            .request(method, url)
            .header(reqwest::header::ACCEPT, "application/json")
            .header("X-Plex-Client-Identifier", &self.client_identifier)
            .header("X-Plex-Product", PRODUCT_NAME)
            .header("X-Plex-Version", env!("CARGO_PKG_VERSION"));
        if let Some(token) = &self.token {
            request = request.header("X-Plex-Token", token);
        }
        if let Some(left) = trakkin_provider_sdk::library::remaining_budget() {
            let reserve = Duration::from_millis(150);
            if left <= reserve {
                return Err(PlexError::Deadline);
            }
            request = request.timeout((left - reserve).min(REQUEST_TIMEOUT));
        }
        Ok(request)
    }
}

impl From<reqwest::Error> for PlexError {
    fn from(error: reqwest::Error) -> Self {
        Self::Transport(error.without_url())
    }
}

impl PlexError {
    pub fn status(&self) -> Option<StatusCode> {
        match self {
            Self::RateLimited(_) => Some(StatusCode::TOO_MANY_REQUESTS),
            Self::Response(status) => Some(*status),
            Self::Deadline
            | Self::Transport(_)
            | Self::InvalidBaseUrl
            | Self::InvalidPath
            | Self::InvalidImageUrl
            | Self::Decode(_)
            | Self::InvalidXml
            | Self::ResponseTooLarge
            | Self::ImageTooLarge
            | Self::ImageNotFound => None,
        }
    }
}

async fn send(request: reqwest::RequestBuilder) -> Result<reqwest::Response, PlexError> {
    let response = request.send().await?;
    if response.status() == StatusCode::TOO_MANY_REQUESTS {
        let delay = retry_after_seconds(response.headers(), SystemTime::now());
        return Err(PlexError::RateLimited(delay));
    }
    if !response.status().is_success() {
        return Err(PlexError::Response(response.status()));
    }
    Ok(response)
}

async fn decode_response<T: DeserializeOwned>(
    response: reqwest::Response,
    maximum_bytes: u64,
) -> Result<T, PlexError> {
    serde_json::from_slice(
        &bounded_body(response, maximum_bytes, PlexError::ResponseTooLarge).await?,
    )
    .map_err(PlexError::Decode)
}

fn public_image_url(path: &str) -> Result<Option<Url>, PlexError> {
    let Ok(mut url) = Url::parse(path) else {
        return Ok(None);
    };
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(PlexError::InvalidImageUrl);
    }
    remove_plex_token(&mut url);
    Ok(Some(url))
}

fn remove_plex_token(url: &mut Url) {
    let query = url
        .query_pairs()
        .filter(|(key, _)| !key.eq_ignore_ascii_case("X-Plex-Token"))
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect::<Vec<_>>();
    url.set_query(None);
    if !query.is_empty() {
        url.query_pairs_mut().extend_pairs(query);
    }
}

pub fn normalize_base_url(value: &str) -> Result<Url, PlexError> {
    let mut url = Url::parse(value).map_err(|_| PlexError::InvalidBaseUrl)?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(PlexError::InvalidBaseUrl);
    }
    url.set_path(&format!("{}/", url.path().trim_end_matches('/')));
    Ok(url)
}

#[cfg(test)]
mod tests {
    use super::{PlexClient, PlexError};

    #[test]
    fn authenticated_requests_are_restricted_to_a_valid_http_origin() {
        for origin in ["http://token@plex.local:32400", "file:///tmp/plex"] {
            assert!(PlexClient::new(origin, Some("secret".into()), "test-client").is_err());
        }
        let client = PlexClient::new(
            "http://plex.local:32400",
            Some("secret".to_owned()),
            "test-client",
        )
        .unwrap();
        assert!(matches!(
            client.request(reqwest::Method::GET, "https://example.com/image.jpg"),
            Err(PlexError::InvalidPath)
        ));
    }

    #[tokio::test]
    async fn response_limits_cover_declared_and_chunked_bodies() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        for chunked in [false, true] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = [0_u8; 4096];
                let received = stream.read(&mut request).await.unwrap();
                assert!(received > 0);
                let response = if chunked {
                    "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n10\r\n0123456789abcdef\r\n10\r\n0123456789abcdef\r\n0\r\n\r\n"
                } else {
                    "HTTP/1.1 200 OK\r\nContent-Length: 32\r\n\r\n0123456789abcdef0123456789abcdef"
                };
                stream.write_all(response.as_bytes()).await.unwrap();
            });
            let response = reqwest::Client::new()
                .get(format!("http://{address}"))
                .send()
                .await
                .unwrap();
            assert!(matches!(
                super::decode_response::<serde_json::Value>(response, 16).await,
                Err(PlexError::ResponseTooLarge)
            ));
            server.await.unwrap();
        }
    }
}
