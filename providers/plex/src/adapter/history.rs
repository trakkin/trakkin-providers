use serde::{Deserialize, Serialize};
use trakkin_provider_sdk::{Timestamp, library::*};

use super::{
    PlexAdapter,
    errors::{native_failure, source_failure},
    library::get_native,
    next_page_offset,
};
use crate::{mapping, model::deserialize_section_id};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Page {
    offset: usize,
    total_size: Option<usize>,
    #[serde(rename = "Metadata", default)]
    items: Vec<Entry>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    history_key: String,
    #[serde(rename = "accountID")]
    account_id: u64,
    viewed_at: i64,
    rating_key: Option<String>,
    key: Option<String>,
    #[serde(
        rename = "librarySectionID",
        default,
        deserialize_with = "deserialize_section_id"
    )]
    library_section_id: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct Cursor {
    source: Key,
    account: Key,
    offset: usize,
    since: i64,
    until: i64,
}

impl PlexAdapter {
    pub(super) async fn history(
        &self,
        source: Key,
        cursor: Option<String>,
        limit: u32,
        since: Option<Timestamp>,
    ) -> Result<EventPage> {
        let connection = self.connection().await?;
        let user = connection.user_id.ok_or_else(Failure::unsupported)?;
        let section = Self::resolve_source_section(&connection, &source)
            .await
            .map_err(source_failure)?;
        let account = connection.account_key();
        let since = since.map_or(0, |time| time.seconds);
        let mut cursor = cursor
            .map(|cursor| serde_json::from_str::<Cursor>(&cursor))
            .transpose()
            .map_err(|_| Failure::invalid("invalid Plex history cursor"))?
            .unwrap_or_else(|| Cursor {
                source: source.clone(),
                account: account.clone(),
                offset: 0,
                since,
                until: trakkin_provider_sdk::common::now_milliseconds().div_euclid(1000) + 1,
            });
        if cursor.source != source || cursor.account != account || cursor.since != since {
            return Err(Failure::invalid(
                "Plex history cursor does not match this source",
            ));
        }
        let page: Page = connection
            .client
            .get_container_page(
                "/status/sessions/history/all",
                &[
                    ("accountID", &user.to_string()),
                    ("librarySectionID", &section.key),
                    ("viewedAt>", &since.saturating_sub(1).to_string()),
                    ("viewedAt<", &cursor.until.to_string()),
                    ("sort", "viewedAt:asc"),
                ],
                cursor.offset,
                limit as usize,
            )
            .await
            .map_err(native_failure)?;
        let returned = page.items.len();
        let next = next_page_offset(cursor.offset, page.offset, returned, page.total_size)
            .filter(|_| returned <= limit as usize)
            .ok_or_else(|| {
                Failure::new(FailureKind::InvalidData, "invalid Plex history page bounds")
            })?;
        let mut events = Vec::new();
        for entry in page.items {
            if entry.account_id != user {
                return Err(Failure::new(
                    FailureKind::InvalidData,
                    "Plex returned another account's history",
                ));
            }
            if entry.viewed_at < since || entry.viewed_at >= cursor.until {
                continue;
            }
            let Some(key) = entry
                .rating_key
                .as_deref()
                .or_else(|| entry.key.as_deref()?.strip_prefix("/library/metadata/"))
            else {
                continue;
            };
            if key.is_empty() || !key.bytes().all(|byte| byte.is_ascii_digit()) {
                continue;
            }
            let belongs = match entry.library_section_id {
                Some(id) => id == section.key,
                None => get_native(&connection, &section, key).await?.is_some(),
            };
            if belongs {
                events.push(Event {
                    id: Some(format!("local:{}", entry.history_key)),
                    item: Some(key.into()),
                    references: vec![mapping::reference(
                        &connection.server.machine_identifier,
                        key,
                    )],
                    kind: EventKind::Completed as i32,
                    time: Some(Moment {
                        kind: Some(moment::Kind::Instant(Timestamp {
                            seconds: entry.viewed_at,
                            nanos: 0,
                        })),
                    }),
                    progress: None,
                });
            }
        }
        cursor.offset = next;
        let done = returned == 0 || page.total_size.is_some_and(|total| next >= total);
        Ok(EventPage {
            events,
            cursor: (!done).then(|| serde_json::to_string(&cursor).expect("cursor serializes")),
            ..Default::default()
        })
    }
}
