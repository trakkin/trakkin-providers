use std::time::Duration;

use reqwest::{
    Client, StatusCode,
    header::{ACCEPT, HeaderMap, HeaderName, HeaderValue, InvalidHeaderValue},
};
use serde::{Deserialize, de::DeserializeOwned};
use url::Url;

const PAGE_SIZE: usize = 200;

#[derive(Debug, thiserror::Error)]
pub(crate) enum PlexError {
    #[error("the Plex server URL is invalid: {0}")]
    InvalidUrl(#[from] url::ParseError),
    #[error("the Plex token contains invalid characters")]
    InvalidToken(#[from] InvalidHeaderValue),
    #[error("Plex rejected the token")]
    Unauthorized,
    #[error("Plex has no such library")]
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
pub(crate) struct Movie {
    pub(crate) rating_key: String,
    pub(crate) title: String,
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
struct Movies {
    total_size: usize,
    #[serde(rename = "Metadata", default)]
    metadata: Vec<Movie>,
}

impl PlexClient {
    pub(crate) fn new(url: &str, token: &str) -> Result<Self, PlexError> {
        let mut token = HeaderValue::from_str(token)?;
        token.set_sensitive(true);
        let headers = HeaderMap::from_iter([
            (ACCEPT, HeaderValue::from_static("application/json")),
            (HeaderName::from_static("x-plex-token"), token),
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

    pub(crate) async fn movies(
        &self,
        section: &str,
        start: usize,
    ) -> Result<(Vec<Movie>, Option<usize>), PlexError> {
        let page: Movies = self
            .get(
                &format!("library/sections/{section}/all"),
                &[
                    ("type", "1"),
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

    async fn get<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, &str)],
    ) -> Result<T, PlexError> {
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
        let envelope: Envelope<T> = response.error_for_status()?.json().await?;
        Ok(envelope.media_container)
    }
}
