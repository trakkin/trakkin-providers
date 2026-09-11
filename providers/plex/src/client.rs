use std::time::Duration;

use reqwest::{
    Client, Response, StatusCode,
    header::{ACCEPT, HeaderMap, HeaderName, HeaderValue, InvalidHeaderValue},
};
use serde::{Deserialize, de::DeserializeOwned};
use url::Url;

use crate::PRODUCT_NAME;

const PAGE_SIZE: usize = 200;

#[derive(Debug, thiserror::Error)]
pub(crate) enum PlexError {
    #[error("the Plex server URL is invalid: {0}")]
    InvalidUrl(#[from] url::ParseError),
    #[error("the Plex token contains invalid characters")]
    InvalidToken(#[from] InvalidHeaderValue),
    #[error("Plex rejected the token")]
    Unauthorized,
    #[error("Plex has no such library or item")]
    NotFound,
    #[error("Plex could not be reached: {0}")]
    Transport(#[from] reqwest::Error),
}

#[derive(Clone)]
pub(crate) struct PlexClient {
    client: Client,
    url: Url,
}

#[derive(Deserialize)]
pub(crate) struct Section {
    pub(crate) key: String,
    pub(crate) title: String,
    #[serde(rename = "type")]
    pub(crate) media_type: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Metadata {
    pub(crate) rating_key: String,
    pub(crate) parent_rating_key: Option<String>,
    pub(crate) grandparent_rating_key: Option<String>,
    #[serde(rename = "type")]
    pub(crate) media_type: String,
    pub(crate) title: String,
    pub(crate) index: Option<u32>,
    pub(crate) parent_index: Option<u32>,
    #[serde(default)]
    pub(crate) view_count: u32,
    #[serde(rename = "Guid", default)]
    pub(crate) guids: Vec<Guid>,
}

#[derive(Deserialize)]
pub(crate) struct Guid {
    pub(crate) id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Envelope<T> {
    media_container: T,
}

#[derive(Deserialize)]
struct Sections {
    #[serde(rename = "Directory", default)]
    directories: Vec<Section>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Page {
    #[serde(default)]
    total_size: usize,
    #[serde(rename = "Metadata", default)]
    metadata: Vec<Metadata>,
}

impl PlexClient {
    pub(crate) fn new(url: &str, token: &str, client_identifier: &str) -> Result<Self, PlexError> {
        let mut token = HeaderValue::from_str(token)?;
        token.set_sensitive(true);
        let headers = HeaderMap::from_iter([
            (ACCEPT, HeaderValue::from_static("application/json")),
            (HeaderName::from_static("x-plex-token"), token),
            (
                HeaderName::from_static("x-plex-client-identifier"),
                HeaderValue::from_str(client_identifier)?,
            ),
            (
                HeaderName::from_static("x-plex-product"),
                HeaderValue::from_static(PRODUCT_NAME),
            ),
            (
                HeaderName::from_static("x-plex-version"),
                HeaderValue::from_static(env!("CARGO_PKG_VERSION")),
            ),
        ]);
        let client = Client::builder()
            .default_headers(headers)
            .timeout(Duration::from_secs(30))
            .build()?;
        Ok(Self {
            client,
            url: Url::parse(url)?,
        })
    }

    pub(crate) async fn sections(&self) -> Result<Vec<Section>, PlexError> {
        let sections: Sections = self.get("library/sections", &[]).await?;
        Ok(sections.directories)
    }

    pub(crate) async fn page(
        &self,
        section: &str,
        media_type: u8,
        start: usize,
    ) -> Result<(Vec<Metadata>, Option<usize>), PlexError> {
        let page: Page = self
            .get(
                &format!("library/sections/{section}/all"),
                &[
                    ("type", &media_type.to_string()),
                    ("includeGuids", "1"),
                    ("X-Plex-Container-Start", &start.to_string()),
                    ("X-Plex-Container-Size", &PAGE_SIZE.to_string()),
                ],
            )
            .await?;
        let next = start + page.metadata.len();
        let more = !page.metadata.is_empty() && next < page.total_size;
        Ok((page.metadata, more.then_some(next)))
    }

    pub(crate) async fn metadata(&self, keys: &[&str]) -> Result<Vec<Metadata>, PlexError> {
        let path = format!("library/metadata/{}", keys.join(","));
        let page: Page = self.get(&path, &[("includeGuids", "1")]).await?;
        Ok(page.metadata)
    }

    pub(crate) async fn set_watched(&self, key: &str, watched: bool) -> Result<(), PlexError> {
        let action = if watched { "scrobble" } else { "unscrobble" };
        let query = [("identifier", "com.plexapp.plugins.library"), ("key", key)];
        self.send(&format!(":/{action}"), &query).await?;
        Ok(())
    }

    async fn get<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, &str)],
    ) -> Result<T, PlexError> {
        let envelope: Envelope<T> = self.send(path, query).await?.json().await?;
        Ok(envelope.media_container)
    }

    async fn send(&self, path: &str, query: &[(&str, &str)]) -> Result<Response, PlexError> {
        let response = self
            .client
            .get(self.url.join(path)?)
            .query(query)
            .send()
            .await?;
        match response.status() {
            StatusCode::UNAUTHORIZED => return Err(PlexError::Unauthorized),
            StatusCode::NOT_FOUND => return Err(PlexError::NotFound),
            _ => {}
        }
        Ok(response.error_for_status()?)
    }
}
