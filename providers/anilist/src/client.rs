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
use trakkin_provider_sdk::http::{bounded_body, retry_after_seconds};

use crate::model::{
    CollectionData, ListEntry, Media, MediaData, SavedEntryData, Viewer, ViewerData,
};

pub(crate) const ENDPOINT: &str = "https://graphql.anilist.co";
const MAX_RESPONSE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_REQUEST_BYTES: usize = 128 * 1024;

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
    #[error("AniList response exceeds the supported bound")]
    ResponseTooLarge,
    #[error("AniList request exceeds the supported bound")]
    RequestTooLarge,
    #[error("AniList transport failed")]
    Transport,
}

#[derive(Clone)]
pub struct AniListClient {
    client: Client,
    endpoint: Url,
    authorization: HeaderValue,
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

    pub async fn resolve_media(
        &self,
        viewer_id: u32,
        media_id: u32,
    ) -> Result<Option<(Media, Option<ListEntry>)>, AniListError> {
        self.lookup_media(viewer_id, media_id, None).await
    }

    pub async fn lookup_media(
        &self,
        viewer_id: u32,
        id: u32,
        mal_type: Option<&str>,
    ) -> Result<Option<(Media, Option<ListEntry>)>, AniListError> {
        let variables = match mal_type {
            Some(kind) => json!({ "idMal": id, "type": kind }),
            None => json!({ "id": id }),
        };
        let data: MediaData = match self
            .execute(
                "ResolveMedia",
                include_str!("queries/resolve_media.graphql"),
                &variables,
            )
            .await
        {
            Ok(data) => data,
            Err(AniListError::Http(404)) => return Ok(None),
            Err(error) => return Err(error),
        };
        let Some(lookup) = data.media else {
            return Ok(None);
        };
        let media_id = lookup.media.id;
        if match mal_type {
            Some(kind) => {
                lookup.media.id_mal != Some(id) || lookup.media.media_type.as_deref() != Some(kind)
            }
            None => media_id != id,
        } {
            return Err(AniListError::InvalidResponse);
        }
        let entry = lookup.media_list_entry;
        if entry.as_ref().is_some_and(|entry| {
            entry.user_id != viewer_id || entry.media_id != media_id || entry.id == 0
        }) {
            return Err(AniListError::InvalidResponse);
        }
        Ok(Some((lookup.media, entry)))
    }

    pub async fn library_page(
        &self,
        viewer_id: u32,
        media_type: &str,
        chunk: u32,
        limit: u32,
    ) -> Result<(Vec<ListEntry>, bool), AniListError> {
        if viewer_id == 0
            || viewer_id > i32::MAX as u32
            || chunk == 0
            || chunk > i32::MAX as u32
            || limit == 0
            || limit > 500
            || !matches!(media_type, "ANIME" | "MANGA")
        {
            return Err(AniListError::Configuration);
        }
        let variables = json!({
            "userId": viewer_id, "type": media_type, "chunk": chunk, "perChunk": limit,
        });
        let data: CollectionData = self
            .execute(
                "LibraryPage",
                include_str!("queries/library_page.graphql"),
                &variables,
            )
            .await?;
        let collection = data.collection.ok_or(AniListError::InvalidResponse)?;
        let next = collection
            .has_next_chunk
            .ok_or(AniListError::InvalidResponse)?;
        let mut entries = std::collections::BTreeMap::new();
        let mut media_ids = std::collections::BTreeMap::new();
        for group in collection.lists.ok_or(AniListError::InvalidResponse)? {
            for entry in group
                .ok_or(AniListError::InvalidResponse)?
                .entries
                .ok_or(AniListError::InvalidResponse)?
            {
                let entry = entry.ok_or(AniListError::InvalidResponse)?;
                if entry.id == 0
                    || entry.media_id == 0
                    || entry.user_id != viewer_id
                    || entry.media.as_ref().is_none_or(|media| {
                        media.id != entry.media_id
                            || media.media_type.as_deref() != Some(media_type)
                    })
                {
                    return Err(AniListError::InvalidResponse);
                }
                if let Some(previous) = entries.get(&entry.id) {
                    if previous != &entry {
                        return Err(AniListError::InvalidResponse);
                    }
                    continue;
                }
                if media_ids.insert(entry.media_id, entry.id).is_some()
                    || entries.len() >= limit as usize
                {
                    return Err(AniListError::InvalidResponse);
                }
                entries.insert(entry.id, entry);
            }
        }
        if next && entries.is_empty() {
            return Err(AniListError::InvalidResponse);
        }
        let entries = entries.into_values().collect();
        Ok((entries, next))
    }

    pub async fn remove_entry(&self, id: u32) -> Result<(), AniListError> {
        let data: Value = self
            .execute(
                "RemoveEntry",
                include_str!("queries/remove_entry.graphql"),
                &json!({"id":id}),
            )
            .await?;
        if data["DeleteMediaListEntry"]["deleted"] != true {
            return Err(AniListError::InvalidResponse);
        }
        Ok(())
    }

    pub async fn save_state(
        &self,
        viewer_id: u32,
        variables: Value,
    ) -> Result<ListEntry, AniListError> {
        let data: SavedEntryData = self
            .execute(
                "SaveState",
                include_str!("queries/save_state.graphql"),
                &variables,
            )
            .await?;
        let entry = data.entry.ok_or(AniListError::InvalidResponse)?;
        if entry.user_id != viewer_id || entry.id == 0 || entry.media_id == 0 {
            return Err(AniListError::InvalidResponse);
        }
        Ok(entry)
    }

    pub(crate) async fn execute<T: DeserializeOwned>(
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
        if payload.len() > MAX_REQUEST_BYTES {
            return Err(AniListError::RequestTooLarge);
        }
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
        let bytes =
            bounded_body(response, MAX_RESPONSE_BYTES, AniListError::ResponseTooLarge).await?;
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
