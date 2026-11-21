use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::Duration,
};

use reqwest::Method;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use tokio::{sync::Mutex, time::Instant};
use trakkin_provider_sdk::library::*;

use super::{
    PlexConnection,
    errors::native_failure,
    library::{get_native, map_item},
};
use crate::{
    capabilities::Capabilities,
    client::{PlexClient, PlexError},
    model::LibrarySection,
};

const HISTORY: &str = "query WatchHistory($account: ID!, $after: String) { user(id: $account) { watchHistory(first: 100, after: $after) { nodes { id date metadataItem { id } } pageInfo { hasNextPage endCursor } } } }";
const BACKDATE: &str = "mutation Backdate($id: ID!, $input: UpdateActivityInput!) { updateActivity(id: $id, input: $input) { id } }";
const TOLERANCE: i64 = 2;

#[derive(Clone)]
pub(super) struct Community {
    account: String,
    graphql: PlexClient,
    discover: PlexClient,
    mutations: Arc<Mutex<Option<Instant>>>,
}

#[derive(Deserialize)]
struct Envelope<T> {
    data: Option<T>,
    #[serde(default)]
    errors: Vec<Value>,
}

#[derive(Deserialize)]
struct History {
    user: User,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct User {
    watch_history: Page,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Page {
    nodes: Vec<Activity>,
    page_info: PageInfo,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PageInfo {
    has_next_page: bool,
    end_cursor: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Activity {
    id: String,
    date: String,
    metadata_item: Option<Id>,
}

#[derive(Deserialize)]
struct Id {
    id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Updated {
    update_activity: Id,
}

enum AppendError {
    Backdate(String, Failure),
    Rejected(Failure),
    Uncertain(Failure),
}

impl Community {
    pub(super) fn new(
        account: String,
        token: &str,
        identifier: &str,
    ) -> std::result::Result<Self, PlexError> {
        Ok(Self {
            account,
            graphql: PlexClient::new("https://community.plex.tv", Some(token.into()), identifier)?,
            discover: PlexClient::new(
                "https://discover.provider.plex.tv",
                Some(token.into()),
                identifier,
            )?,
            mutations: Arc::default(),
        })
    }

    async fn graphql<T: DeserializeOwned>(&self, query: &str, variables: Value) -> Result<T> {
        let response: Envelope<T> = self
            .graphql
            .post_json("/api", &json!({ "query": query, "variables": variables }))
            .await
            .map_err(native_failure)?;
        if !response.errors.is_empty() {
            return Err(Failure::new(
                FailureKind::InvalidData,
                "Plex Community rejected the history operation",
            ));
        }
        response.data.ok_or_else(|| {
            Failure::new(
                FailureKind::InvalidData,
                "Plex Community omitted history data",
            )
        })
    }

    async fn matching(&self, media: &str, start: i64, end: i64) -> Result<BTreeSet<String>> {
        Ok(self
            .activities(media)
            .await?
            .into_iter()
            .filter_map(|(id, time)| (start..=end).contains(&time).then_some(id))
            .collect())
    }

    async fn activities(&self, media: &str) -> Result<BTreeMap<String, i64>> {
        let mut cursor = None;
        let mut seen = BTreeSet::new();
        let mut ids = BTreeMap::new();
        for _ in 0..100 {
            let history: History = self
                .graphql(HISTORY, json!({ "account": self.account, "after": cursor }))
                .await?;
            let page = history.user.watch_history;
            for event in page.nodes {
                if !event.metadata_item.is_some_and(|item| item.id == media) {
                    continue;
                }
                let date = OffsetDateTime::parse(&event.date, &Rfc3339).map_err(|_| {
                    Failure::new(
                        FailureKind::InvalidData,
                        "invalid Plex Community history date",
                    )
                })?;
                if event.id.is_empty() || ids.insert(event.id, date.unix_timestamp()).is_some() {
                    return Err(Failure::new(
                        FailureKind::InvalidData,
                        "ambiguous Plex Community activity identity",
                    ));
                }
            }
            if !page.page_info.has_next_page {
                return Ok(ids);
            }
            cursor = page
                .page_info
                .end_cursor
                .filter(|cursor| seen.insert(cursor.clone()));
            if cursor.is_none() {
                break;
            }
        }
        Err(Failure::new(
            FailureKind::Unavailable,
            "Plex Community history could not be checked completely",
        ))
    }

    async fn append(
        &self,
        media: &str,
        seconds: i64,
        date: String,
    ) -> std::result::Result<String, AppendError> {
        let mut next_mutation = self.mutations.lock().await;
        if next_mutation.is_some_and(|next| next > Instant::now()) {
            return Err(AppendError::Rejected(
                Failure::new(
                    FailureKind::RateLimited,
                    "Plex Community history write limit reached",
                )
                .with_retry_after(Duration::from_secs(11)),
            ));
        }
        if !self
            .matching(
                media,
                seconds.saturating_sub(TOLERANCE),
                seconds.saturating_add(TOLERANCE),
            )
            .await
            .map_err(AppendError::Rejected)?
            .is_empty()
        {
            return Err(AppendError::Rejected(Failure::new(
                FailureKind::InvalidData,
                "A nearby play requires review; no new activity created",
            )));
        }
        let now = OffsetDateTime::now_utc().unix_timestamp();
        let before = self
            .matching(media, now.saturating_sub(TOLERANCE), i64::MAX)
            .await
            .map_err(AppendError::Rejected)?;
        require_budget(Duration::from_secs(6)).map_err(AppendError::Rejected)?;
        self.discover
            .send_with_query(
                Method::GET,
                "/actions/scrobble",
                &[("identifier", "tv.plex.provider.discover"), ("key", media)],
            )
            .await
            .map_err(|error| AppendError::Uncertain(native_failure(error)))?;
        *next_mutation = Some(Instant::now() + Duration::from_secs(11));
        let mut activity = None;
        for _ in 0..3 {
            let after = self
                .matching(
                    media,
                    now.saturating_sub(TOLERANCE),
                    OffsetDateTime::now_utc()
                        .unix_timestamp()
                        .saturating_add(TOLERANCE),
                )
                .await
                .map_err(AppendError::Uncertain)?;
            let mut added = after.difference(&before);
            if let Some(found) = added.next() {
                if added.next().is_some() {
                    break;
                }
                activity = Some(found.clone());
                break;
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        let activity = activity.ok_or_else(|| {
            AppendError::Uncertain(Failure::new(
                FailureKind::Unavailable,
                "Plex did not identify a unique new history entry",
            ))
        })?;
        let receipt = format!("community:{activity}");
        require_budget(Duration::from_secs(2))
            .map_err(|failure| AppendError::Backdate(receipt.clone(), failure))?;
        let updated: Updated = self
            .graphql(
                BACKDATE,
                json!({ "id": activity, "input": { "date": date } }),
            )
            .await
            .map_err(|failure| AppendError::Backdate(receipt.clone(), failure))?;
        if updated.update_activity.id != activity {
            return Err(AppendError::Backdate(
                receipt,
                Failure::new(
                    FailureKind::InvalidData,
                    "Plex did not confirm the history date update",
                ),
            ));
        }
        Ok(receipt)
    }
}

pub(super) async fn get_event(
    connection: &PlexConnection,
    section: &LibrarySection,
    item: String,
    native_id: String,
) -> Result<Event> {
    let community = connection
        .community
        .as_ref()
        .ok_or_else(Failure::unsupported)?;
    let id = native_id
        .strip_prefix("community:")
        .ok_or_else(Failure::unsupported)?;
    let native = get_native(connection, section, &item)
        .await?
        .ok_or_else(Failure::unsupported)?;
    let media = native
        .guid
        .as_deref()
        .and_then(cloud_key)
        .ok_or_else(Failure::unsupported)?;
    let seconds = community
        .activities(media)
        .await?
        .get(id)
        .copied()
        .ok_or_else(|| {
            Failure::new(
                FailureKind::Unavailable,
                "Plex did not return the requested activity",
            )
        })?;
    Ok(Event {
        id: Some(native_id),
        item: Some(item),
        references: vec![],
        kind: EventKind::Completed as i32,
        time: Some(Moment {
            kind: Some(moment::Kind::Instant(trakkin_provider_sdk::Timestamp {
                seconds,
                nanos: 0,
            })),
        }),
        progress: None,
    })
}

pub(super) async fn append(
    connection: &PlexConnection,
    section: &LibrarySection,
    write: Write,
) -> WriteResult {
    let item = write.item.clone();
    match append_event(connection, section, write).await {
        Ok(result) => result,
        Err(AppendError::Rejected(error)) => WriteResult::rejected(item, error),
        Err(AppendError::Uncertain(error)) => WriteResult::uncertain(item, error),
        Err(AppendError::Backdate(receipt, error)) => WriteResult {
            native_event_id: Some(receipt),
            ..WriteResult::uncertain(item, error)
        },
    }
}

async fn append_event(
    connection: &PlexConnection,
    section: &LibrarySection,
    write: Write,
) -> std::result::Result<WriteResult, AppendError> {
    let unavailable = || AppendError::Rejected(Failure::unsupported());
    let community = connection.community.as_ref().ok_or_else(unavailable)?;
    let operation = write.operation();
    let Some(event) = write.event else {
        return Err(unavailable());
    };
    if operation != Operation::AppendEvent
        || !write.fields.is_empty()
        || event.kind != EventKind::Completed as i32
    {
        return Err(unavailable());
    }
    let Some(moment::Kind::Instant(time)) = event.time.and_then(|time| time.kind) else {
        return Err(unavailable());
    };
    let date = OffsetDateTime::from_unix_timestamp(time.seconds)
        .ok()
        .filter(|date| *date <= OffsetDateTime::now_utc())
        .and_then(|date| date.format(&Rfc3339).ok())
        .ok_or_else(unavailable)?;
    let native = get_native(connection, section, &write.item)
        .await
        .map_err(AppendError::Rejected)?
        .filter(|item| Capabilities::for_item(&item.media_type).can_append_history())
        .ok_or_else(unavailable)?;
    let mapped = map_item(connection, section, &native).await;
    if let Some(expected) = write.expected_revision.as_ref()
        && mapped
            .state
            .as_ref()
            .and_then(|state| state.revision.as_ref())
            != Some(expected)
    {
        return Ok(WriteResult::conflicted(mapped));
    }
    let media = native
        .guid
        .as_deref()
        .and_then(cloud_key)
        .ok_or_else(unavailable)?;
    let receipt = community.append(media, time.seconds, date).await?;
    Ok(WriteResult {
        native_event_id: Some(receipt),
        ..WriteResult::applied(mapped)
    })
}

fn cloud_key(guid: &str) -> Option<&str> {
    let (kind, key) = guid.strip_prefix("plex://")?.split_once('/')?;
    (matches!(kind, "episode" | "movie")
        && key.len() == 24
        && key.bytes().all(|byte| byte.is_ascii_hexdigit()))
    .then_some(key)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use wiremock::{
        Mock, MockServer, Request, ResponseTemplate,
        matchers::{method, path, query_param},
    };

    use super::*;

    #[tokio::test]
    async fn backdates_only_the_unique_new_activity_and_skips_existing_history() {
        backdate(false).await;
    }

    #[tokio::test]
    async fn interrupted_backdate_preserves_the_current_play_and_its_receipt() {
        backdate(true).await;
    }

    async fn backdate(interrupted: bool) {
        let server = MockServer::start().await;
        let cloud = PlexClient::new(&server.uri(), Some("fixture".into()), "fixture").unwrap();
        let community = Community {
            account: "viewer".into(),
            graphql: cloud.clone(),
            discover: cloud,
            mutations: Arc::default(),
        };
        let scrobbled = Arc::new(AtomicBool::new(false));
        let dated = Arc::new(AtomicBool::new(false));
        let desired = "2026-01-01T12:00:00Z";
        let current = OffsetDateTime::now_utc().format(&Rfc3339).unwrap();
        let old =
            json!({"id":"old-play","date":"2025-01-01T12:00:00Z","metadataItem":{"id":"movie"}});
        Mock::given(method("GET"))
            .and(path("/actions/scrobble"))
            .and(query_param("key", "movie"))
            .respond_with({
                let scrobbled = scrobbled.clone();
                move |_: &Request| {
                    assert!(!scrobbled.swap(true, Ordering::SeqCst));
                    ResponseTemplate::new(200)
                }
            })
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST")).and(path("/api")).respond_with({ let dated = dated.clone(); move |request: &Request| {
            let data: Value = serde_json::from_slice(&request.body).unwrap();
            if data["query"] == BACKDATE {
                assert_eq!(data["variables"], json!({"id":"new-play","input":{"date":desired}}));
                if interrupted{return ResponseTemplate::new(503);}
                assert!(!dated.swap(true, Ordering::SeqCst));
                return ResponseTemplate::new(200).set_body_json(json!({"data":{"updateActivity":{"id":"new-play"}}}));
            }
            assert_eq!(data["variables"]["account"], "viewer");
            let mut entries = vec![old.clone()];
            if scrobbled.load(Ordering::SeqCst) {
                let date = if dated.load(Ordering::SeqCst) { desired } else { current.as_str() };
                entries.push(json!({"id":"new-play","date":date,"metadataItem":{"id":"movie"}}));
            }
            ResponseTemplate::new(200).set_body_json(json!({"data":{"user":{"watchHistory":{"nodes":entries,"pageInfo":{"hasNextPage":false}}}}}))
        }}).mount(&server).await;
        let seconds = OffsetDateTime::parse(desired, &Rfc3339)
            .unwrap()
            .unix_timestamp();
        if interrupted {
            assert!(
                matches!(community.append("movie",seconds,desired.into()).await,Err(AppendError::Backdate(id,_)) if id=="community:new-play")
            );
            assert!(!dated.load(Ordering::SeqCst));
            assert_ne!(
                community.activities("movie").await.unwrap()["new-play"],
                seconds
            );
            return;
        }
        assert_eq!(
            community
                .append("movie", seconds, desired.into())
                .await
                .ok()
                .as_deref(),
            Some("community:new-play")
        );
        assert!(dated.load(Ordering::SeqCst));
        *community.mutations.lock().await = None;
        assert!(matches!(
            community.append("movie", seconds, desired.into()).await,
            Err(AppendError::Rejected(_))
        ));
    }
}
