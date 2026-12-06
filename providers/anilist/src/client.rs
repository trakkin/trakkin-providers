use std::{
    net::IpAddr,
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use reqwest::{
    Client, StatusCode, Url,
    header::{AUTHORIZATION, HeaderMap, HeaderValue},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use tokio::sync::Mutex;
use trakkin_provider_sdk::http::{bounded_body, content_type, retry_after_seconds};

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
    #[error("AniList quota requires waiting {0} seconds before the next request")]
    QuotaHold(u64),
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
    #[error("Insufficient time to start another AniList request")]
    Deadline,
    #[error("AniList transport failed")]
    Transport,
}

#[derive(Clone)]
pub struct AniListClient {
    client: Client,
    endpoint: Url,
    authorization: HeaderValue,
    retry_at: Arc<Mutex<Option<Instant>>>,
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
            retry_at: Arc::new(Mutex::new(None)),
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
            .send(
                "RemoveEntry",
                include_str!("queries/remove_entry.graphql"),
                &json!({"id":id}),
                Duration::from_secs(2),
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
            .send(
                "SaveState",
                include_str!("queries/save_state.graphql"),
                &variables,
                Duration::from_secs(2),
            )
            .await?;
        let entry = data.entry.ok_or(AniListError::InvalidResponse)?;
        if entry.user_id != viewer_id || entry.id == 0 || entry.media_id == 0 {
            return Err(AniListError::InvalidResponse);
        }
        Ok(entry)
    }

    pub async fn read_artwork(
        &self,
        value: &str,
        maximum_bytes: u64,
    ) -> Result<(Vec<u8>, String), AniListError> {
        let url = Url::parse(value).map_err(|_| AniListError::Configuration)?;
        if url.scheme() != "https"
            || url.host_str() != Some("s4.anilist.co")
            || url.port_or_known_default() != Some(443)
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
        {
            return Err(AniListError::Configuration);
        }
        let response = self
            .client
            .get(url)
            .timeout(Duration::from_secs(20))
            .send()
            .await?;
        if !response.status().is_success() {
            return Err(AniListError::Http(response.status().as_u16()));
        }
        let content_type = content_type(response.headers())
            .unwrap_or_default()
            .to_owned();
        if !matches!(
            content_type.as_str(),
            "image/jpeg" | "image/png" | "image/webp" | "image/gif"
        ) {
            return Err(AniListError::InvalidResponse);
        }
        let content = bounded_body(response, maximum_bytes, AniListError::ResponseTooLarge).await?;
        Ok((content, content_type))
    }

    pub(crate) async fn execute<T: DeserializeOwned>(
        &self,
        operation_name: &'static str,
        query: &'static str,
        variables: &Value,
    ) -> Result<T, AniListError> {
        self.send(operation_name, query, variables, Duration::from_millis(150))
            .await
    }

    async fn send<T: DeserializeOwned>(
        &self,
        operation_name: &'static str,
        query: &'static str,
        variables: &Value,
        minimum_budget: Duration,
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
        let mut gate = self.retry_at.lock().await;
        if let Some(remaining) =
            gate.and_then(|deadline| deadline.checked_duration_since(Instant::now()))
        {
            return Err(AniListError::QuotaHold(
                remaining.as_secs().saturating_add(1),
            ));
        }
        let budget = trakkin_provider_sdk::library::remaining_budget().unwrap_or(Duration::MAX);
        if budget < minimum_budget {
            return Err(AniListError::Deadline);
        }
        let response = self
            .client
            .post(self.endpoint.clone())
            .timeout(
                budget
                    .saturating_sub(Duration::from_millis(100))
                    .min(Duration::from_secs(15)),
            )
            .header(AUTHORIZATION, self.authorization.clone())
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(payload)
            .send()
            .await?;
        let status = response.status();
        let retry_seconds = retry_seconds(response.headers(), SystemTime::now());
        if status == StatusCode::TOO_MANY_REQUESTS
            || response
                .headers()
                .get("x-ratelimit-remaining")
                .is_some_and(|value| value == "0")
        {
            *gate = Some(Instant::now() + Duration::from_secs(retry_seconds));
        }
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
                    429 => {
                        *gate = Some(Instant::now() + Duration::from_secs(retry_seconds));
                        return Err(AniListError::RateLimited(retry_seconds));
                    }
                    _ => {}
                }
            }
            return Err(error);
        }
        envelope.data.ok_or(AniListError::InvalidResponse)
    }
}

fn retry_seconds(headers: &HeaderMap, now: SystemTime) -> u64 {
    let after = retry_after_seconds(headers, now);
    let now = now.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let reset = headers
        .get("x-ratelimit-reset")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
        .map(|reset| reset.saturating_sub(now));
    after
        .into_iter()
        .chain(reset)
        .max()
        .unwrap_or(60)
        .clamp(1, 3600)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quota_delay_respects_http_dates_and_later_reset_times() {
        let now = UNIX_EPOCH + Duration::from_millis(1250);
        let mut headers = HeaderMap::new();
        headers.insert(
            "retry-after",
            "Thu, 01 Jan 1970 00:00:06 GMT".parse().unwrap(),
        );
        assert_eq!(retry_seconds(&headers, now), 5);
        headers.insert("x-ratelimit-reset", "12".parse().unwrap());
        assert_eq!(retry_seconds(&headers, now), 11);
        headers.insert("retry-after", u64::MAX.into());
        assert_eq!(retry_seconds(&headers, now), 3600);
    }
}
