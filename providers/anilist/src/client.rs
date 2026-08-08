use std::time::Duration;

use reqwest::{
    Client, StatusCode,
    header::{AUTHORIZATION, HeaderMap, HeaderValue, InvalidHeaderValue, RETRY_AFTER},
};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};

pub(crate) const ENDPOINT: &str = "https://graphql.anilist.co";
const LOOKUP_SIZE: usize = 50;

#[derive(Debug, thiserror::Error)]
pub(crate) enum AniListError {
    #[error("the AniList token contains invalid characters")]
    InvalidToken(#[from] InvalidHeaderValue),
    #[error("AniList rejected the token")]
    Unauthorized,
    #[error("AniList allows another request in {0} seconds")]
    RateLimited(u64),
    #[error("AniList returned an error: {0}")]
    Graphql(String),
    #[error("AniList could not be reached: {0}")]
    Transport(#[from] reqwest::Error),
}

#[derive(Clone)]
pub(crate) struct AniListClient {
    client: Client,
    endpoint: String,
}

#[derive(Deserialize)]
pub(crate) struct Entry {
    pub(crate) status: Option<String>,
    #[serde(default)]
    pub(crate) progress: u32,
    #[serde(rename = "updatedAt")]
    pub(crate) updated_at: Option<i64>,
    pub(crate) media: Media,
}

#[derive(Deserialize)]
pub(crate) struct Media {
    pub(crate) id: u32,
    pub(crate) title: Title,
    pub(crate) episodes: Option<u32>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Title {
    pub(crate) user_preferred: String,
}

#[derive(Deserialize)]
struct ViewerData {
    #[serde(rename = "Viewer")]
    viewer: Viewer,
}

#[derive(Deserialize)]
struct Viewer {
    id: u32,
}

#[derive(Deserialize)]
struct CollectionData {
    #[serde(rename = "MediaListCollection")]
    collection: Collection,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Collection {
    has_next_chunk: bool,
    lists: Vec<List>,
}

#[derive(Deserialize)]
struct List {
    entries: Vec<Entry>,
}

#[derive(Deserialize)]
struct LookupData {
    #[serde(rename = "Page")]
    page: LookupPage,
}

#[derive(Deserialize)]
struct LookupPage {
    media: Vec<LookupMedia>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LookupMedia {
    #[serde(flatten)]
    media: Media,
    media_list_entry: Option<LookupEntry>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LookupEntry {
    status: Option<String>,
    progress: Option<u32>,
    updated_at: Option<i64>,
}

#[derive(Deserialize)]
struct SaveData {
    #[serde(rename = "SaveMediaListEntry")]
    entry: Entry,
}

#[derive(Deserialize)]
struct Envelope {
    data: Option<Value>,
    #[serde(default)]
    errors: Vec<GraphqlError>,
}

#[derive(Deserialize)]
struct GraphqlError {
    message: String,
}

impl Entry {
    pub(crate) fn revision(&self) -> Option<String> {
        self.updated_at.map(|updated_at| updated_at.to_string())
    }
}

impl AniListClient {
    pub(crate) fn new(token: &str, endpoint: &str) -> Result<Self, AniListError> {
        let mut authorization = HeaderValue::from_str(&format!("Bearer {token}"))?;
        authorization.set_sensitive(true);
        let client = Client::builder()
            .default_headers(HeaderMap::from_iter([(AUTHORIZATION, authorization)]))
            .timeout(Duration::from_secs(30))
            .user_agent(concat!("Trakkin-AniList/", env!("CARGO_PKG_VERSION")))
            .build()?;
        Ok(Self {
            client,
            endpoint: endpoint.to_owned(),
        })
    }

    pub(crate) async fn viewer_id(&self) -> Result<u32, AniListError> {
        let data: ViewerData = self
            .execute(include_str!("queries/viewer.graphql"), json!({}))
            .await?;
        Ok(data.viewer.id)
    }

    pub(crate) async fn library_page(
        &self,
        user_id: u32,
        chunk: u32,
    ) -> Result<(Vec<Entry>, bool), AniListError> {
        let data: CollectionData = self
            .execute(
                include_str!("queries/library_page.graphql"),
                json!({ "userId": user_id, "chunk": chunk }),
            )
            .await?;
        let entries = data
            .collection
            .lists
            .into_iter()
            .flat_map(|list| list.entries)
            .collect();
        Ok((entries, data.collection.has_next_chunk))
    }

    pub(crate) async fn lookup(&self, ids: &[u32]) -> Result<Vec<Entry>, AniListError> {
        let mut entries = Vec::new();
        for ids in ids.chunks(LOOKUP_SIZE) {
            let data: LookupData = self
                .execute(
                    include_str!("queries/lookup.graphql"),
                    json!({ "ids": ids }),
                )
                .await?;
            entries.extend(data.page.media.into_iter().map(|found| {
                let entry = found.media_list_entry.as_ref();
                Entry {
                    status: entry.and_then(|entry| entry.status.clone()),
                    progress: entry.and_then(|entry| entry.progress).unwrap_or_default(),
                    updated_at: entry.and_then(|entry| entry.updated_at),
                    media: found.media,
                }
            }));
        }
        Ok(entries)
    }

    // Variables that are left out keep their value on AniList.
    pub(crate) async fn save_entry(
        &self,
        media_id: u32,
        status: Option<&str>,
        progress: Option<u32>,
    ) -> Result<Entry, AniListError> {
        let mut variables = json!({ "mediaId": media_id });
        if let Some(status) = status {
            variables["status"] = status.into();
        }
        if let Some(progress) = progress {
            variables["progress"] = progress.into();
        }
        let data: SaveData = self
            .execute(include_str!("queries/save_entry.graphql"), variables)
            .await?;
        Ok(data.entry)
    }

    async fn execute<T: DeserializeOwned>(
        &self,
        query: &str,
        variables: Value,
    ) -> Result<T, AniListError> {
        let response = self
            .client
            .post(&self.endpoint)
            .json(&json!({ "query": query, "variables": variables }))
            .send()
            .await?;
        match response.status() {
            StatusCode::UNAUTHORIZED => return Err(AniListError::Unauthorized),
            StatusCode::TOO_MANY_REQUESTS => {
                return Err(AniListError::RateLimited(retry_after(response.headers())));
            }
            _ => {}
        }
        let envelope: Envelope = response.json().await?;
        if let Some(error) = envelope.errors.into_iter().next() {
            return Err(AniListError::Graphql(error.message));
        }
        serde_json::from_value(envelope.data.unwrap_or_default())
            .map_err(|error| AniListError::Graphql(error.to_string()))
    }
}

fn retry_after(headers: &HeaderMap) -> u64 {
    headers
        .get(RETRY_AFTER)
        .and_then(|value| value.to_str().ok()?.parse().ok())
        .unwrap_or(60)
}
