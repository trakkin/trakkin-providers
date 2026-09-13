use std::{
    net::IpAddr,
    time::{Duration, SystemTime},
};

use reqwest::{
    Client, StatusCode, Url,
    header::{AUTHORIZATION, HeaderValue},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use trakkin_provider_sdk::http::retry_after_seconds;

pub(crate) const ENDPOINT: &str = "https://graphql.anilist.co";
const LOOKUP_SIZE: usize = 50;

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum AniListError {
    #[error("invalid AniList endpoint or access token")]
    Configuration,
    #[error("AniList authentication was rejected")]
    Authentication,
    #[error("AniList request is forbidden")]
    Permission,
    #[error("AniList rate limit requires waiting {0} seconds")]
    RateLimited(u64),
    #[error("AniList returned HTTP status {0}")]
    Http(u16),
    #[error("AniList returned a GraphQL operation error")]
    Graphql,
    #[error("AniList response was incomplete or invalid")]
    InvalidResponse,
    #[error("AniList transport failed")]
    Transport,
}

#[derive(Clone)]
pub struct AniListClient {
    client: Client,
    endpoint: Url,
    authorization: HeaderValue,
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

#[derive(Clone, Debug, Eq, PartialEq, Deserialize)]
pub struct Viewer {
    pub id: u32,
    pub name: String,
}

#[derive(Deserialize)]
struct ViewerData {
    #[serde(rename = "Viewer")]
    viewer: Option<Viewer>,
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

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Operation<'a> {
    operation_name: &'static str,
    query: &'static str,
    variables: &'a Value,
}

#[derive(Deserialize)]
struct Envelope<T> {
    data: Option<T>,
    #[serde(default)]
    errors: Vec<GraphqlError>,
}

#[derive(Deserialize)]
struct GraphqlError {
    status: Option<u16>,
    extensions: Option<GraphqlExtensions>,
}

#[derive(Deserialize)]
struct GraphqlExtensions {
    status: Option<u16>,
}

impl Entry {
    pub(crate) fn revision(&self) -> Option<String> {
        self.updated_at.map(|updated_at| updated_at.to_string())
    }
}

impl From<reqwest::Error> for AniListError {
    fn from(_: reqwest::Error) -> Self {
        Self::Transport
    }
}

impl AniListClient {
    pub fn new(token: &str) -> Result<Self, AniListError> {
        Self::with_endpoint(token, ENDPOINT)
    }

    pub fn with_endpoint(token: &str, endpoint: &str) -> Result<Self, AniListError> {
        let endpoint = Url::parse(endpoint).map_err(|_| AniListError::Configuration)?;
        let local = endpoint.host_str().is_some_and(|host| {
            host == "localhost"
                || host
                    .trim_matches(['[', ']'])
                    .parse::<IpAddr>()
                    .is_ok_and(|host| host.is_loopback())
        });
        let official = endpoint.scheme() == "https"
            && endpoint.host_str() == Some("graphql.anilist.co")
            && endpoint.port_or_known_default() == Some(443)
            && endpoint.path() == "/";
        if (!official && !(local && matches!(endpoint.scheme(), "http" | "https")))
            || !endpoint.username().is_empty()
            || endpoint.password().is_some()
            || endpoint.query().is_some()
            || endpoint.fragment().is_some()
            || token.is_empty()
            || token.len() > 4096
        {
            return Err(AniListError::Configuration);
        }
        let mut authorization = HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|_| AniListError::Configuration)?;
        authorization.set_sensitive(true);
        let client = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(15))
            .user_agent(concat!("Trakkin-AniList/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|_| AniListError::Configuration)?;
        Ok(Self {
            client,
            endpoint,
            authorization,
        })
    }

    pub async fn viewer(&self) -> Result<Viewer, AniListError> {
        let response: ViewerData = self
            .execute(
                "ViewerIdentity",
                include_str!("queries/viewer_identity.graphql"),
                &json!({}),
            )
            .await?;
        response
            .viewer
            .filter(|viewer| {
                viewer.id > 0 && viewer.id <= i32::MAX as u32 && !viewer.name.is_empty()
            })
            .ok_or(AniListError::InvalidResponse)
    }

    pub(crate) async fn library_page(
        &self,
        user_id: u32,
        chunk: u32,
    ) -> Result<(Vec<Entry>, bool), AniListError> {
        let data: CollectionData = self
            .execute(
                "LibraryPage",
                include_str!("queries/library_page.graphql"),
                &json!({ "userId": user_id, "chunk": chunk }),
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
                    "Lookup",
                    include_str!("queries/lookup.graphql"),
                    &json!({ "ids": ids }),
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
            .execute(
                "SaveEntry",
                include_str!("queries/save_entry.graphql"),
                &variables,
            )
            .await?;
        Ok(data.entry)
    }

    async fn execute<T: DeserializeOwned>(
        &self,
        operation_name: &'static str,
        query: &'static str,
        variables: &Value,
    ) -> Result<T, AniListError> {
        let payload = serde_json::to_vec(&Operation {
            operation_name,
            query,
            variables,
        })
        .map_err(|_| AniListError::Configuration)?;
        let response = self
            .client
            .post(self.endpoint.clone())
            .header(AUTHORIZATION, self.authorization.clone())
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(payload)
            .send()
            .await?;
        let status = response.status();
        let retry_seconds =
            retry_after_seconds(response.headers(), SystemTime::now()).unwrap_or(60);
        if !status.is_success() {
            return Err(match status {
                StatusCode::UNAUTHORIZED => AniListError::Authentication,
                StatusCode::FORBIDDEN => AniListError::Permission,
                StatusCode::TOO_MANY_REQUESTS => AniListError::RateLimited(retry_seconds),
                _ => AniListError::Http(status.as_u16()),
            });
        }
        let bytes = response.bytes().await?;
        let envelope: Envelope<T> =
            serde_json::from_slice(&bytes).map_err(|_| AniListError::InvalidResponse)?;
        if !envelope.errors.is_empty() {
            if envelope.data.is_some() {
                return Err(AniListError::Graphql);
            }
            let status = envelope.errors.iter().filter_map(|error| {
                error.status.or_else(|| {
                    error
                        .extensions
                        .as_ref()
                        .and_then(|extensions| extensions.status)
                })
            });
            let mut error = AniListError::Graphql;
            for status in status {
                match status {
                    401 => return Err(AniListError::Authentication),
                    403 => error = AniListError::Permission,
                    429 => return Err(AniListError::RateLimited(retry_seconds)),
                    _ => {}
                }
            }
            return Err(error);
        }
        envelope.data.ok_or(AniListError::InvalidResponse)
    }
}
