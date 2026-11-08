use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use trakkin_provider_sdk::{Timestamp, library::*};

use super::{AniListAdapter, errors::native_failure};
use crate::mapping::MediaDomain;

#[derive(Deserialize, Serialize)]
struct Cursor {
    source: Key,
    since: i64,
    page: i32,
    limit: u32,
    previous_ids: BTreeSet<u64>,
}

#[derive(Deserialize)]
struct Response {
    #[serde(rename = "Page")]
    page: Page,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Page {
    page_info: PageInfo,
    activities: Vec<Option<Activity>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PageInfo {
    has_next_page: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Activity {
    id: u64,
    user_id: u32,
    status: String,
    progress: Option<String>,
    created_at: i64,
    media: Option<Media>,
}

#[derive(Deserialize)]
struct Media {
    id: u32,
    #[serde(rename = "type")]
    kind: String,
}

impl AniListAdapter {
    pub(super) async fn history(
        &self,
        source: Key,
        cursor: Option<String>,
        limit: u32,
        since: Option<Timestamp>,
    ) -> Result<EventPage> {
        let (session, domain) = self.source(&source).await?;
        let since = since.map_or(0, |time| time.seconds.max(0));
        let limit = limit.min(50);
        let mut cursor = cursor
            .map(|cursor| serde_json::from_str::<Cursor>(&cursor))
            .transpose()
            .map_err(|_| Failure::invalid("invalid AniList history cursor"))?
            .unwrap_or_else(|| Cursor {
                source: source.clone(),
                since,
                page: 1,
                limit,
                previous_ids: BTreeSet::new(),
            });
        if cursor.source != source
            || cursor.since != since
            || cursor.page < 1
            || limit == 0
            || cursor.limit != limit
            || session.viewer.id > i32::MAX as u32
            || since > i32::MAX.into()
        {
            return Err(Failure::invalid(
                "AniList history cursor does not match this source",
            ));
        }
        let variables = serde_json::json!({
            "viewer": session.viewer.id,
            "page": cursor.page,
            "limit": limit,
            "since": since.saturating_sub(1).max(0),
        });
        let response: Response = session
            .client
            .execute(
                "LibraryEvents",
                include_str!("../queries/library_events.graphql"),
                &variables,
            )
            .await
            .map_err(native_failure)?;
        let more = response.page.page_info.has_next_page;
        if response.page.activities.len() > limit as usize {
            return Err(Failure::new(
                FailureKind::InvalidData,
                "AniList returned too many activities",
            ));
        }
        let mut ids = BTreeSet::new();
        let mut events = Vec::new();
        for activity in response.page.activities.into_iter().flatten() {
            if activity.user_id != session.viewer.id {
                return Err(Failure::new(
                    FailureKind::InvalidData,
                    "AniList returned another account's activity",
                ));
            }
            if ids.insert(activity.id)
                && !cursor.previous_ids.contains(&activity.id)
                && let Some(event) = event(activity, domain)
            {
                events.push(event);
            }
        }
        if more {
            if ids.is_subset(&cursor.previous_ids) {
                return Err(Failure::new(
                    FailureKind::InvalidData,
                    "AniList history did not advance",
                ));
            }
            cursor.previous_ids = ids;
            cursor.page = cursor
                .page
                .checked_add(1)
                .ok_or_else(|| Failure::invalid("too many AniList event pages"))?;
        }
        Ok(EventPage {
            events,
            cursor: more.then(|| serde_json::to_string(&cursor).expect("cursor serializes")),
            ..Default::default()
        })
    }
}

fn event(activity: Activity, domain: MediaDomain) -> Option<Event> {
    let media = activity
        .media
        .filter(|media| media.kind == domain.native_type())?;
    let (event_kind, progress) = match activity.status.as_str() {
        "completed" => (EventKind::Completed, None),
        "watched episode" | "read chapter" => {
            let count = activity.progress?.rsplit('-').next()?.trim().parse().ok()?;
            (
                EventKind::Progressed,
                Some(Progress {
                    axis: domain.activity_axis().name().into(),
                    count,
                }),
            )
        }
        _ => return None,
    };
    Some(Event {
        id: Some(activity.id.to_string()),
        item: Some(media.id.to_string()),
        references: vec![crate::mapping::reference(media.id)],
        kind: event_kind as i32,
        progress,
        time: Some(Moment {
            kind: Some(moment::Kind::Instant(Timestamp {
                seconds: activity.created_at,
                nanos: 0,
            })),
        }),
    })
}
