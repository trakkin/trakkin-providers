use std::collections::BTreeSet;

use reqwest::{Method, StatusCode};
use trakkin_provider_sdk::{control::async_trait, library::*};

use super::{PlexAdapter, errors::native_failure};
use crate::{
    client::PlexClient,
    mapping,
    model::{MediaItem, MetadataContainer},
};

const LIBRARY: &str = "com.plexapp.plugins.library";
const PAGE_SIZE: usize = 200;

const MOVIE: u8 = 1;
const SHOW: u8 = 2;
const EPISODE: u8 = 4;

#[async_trait]
impl LibraryProvider for PlexAdapter {
    // Shows are listed first, then all seasons, then all episodes. The cursor holds the media type and an offset.
    async fn list_items(&self, source: Key, cursor: Option<String>) -> Result<ItemPage> {
        let client = self.client().await?;
        let section = section_key(&source)?;
        let (media_type, start) = match &cursor {
            None => {
                let sections = Self::sections(&client).await.map_err(native_failure)?;
                let section = sections.iter().find(|candidate| candidate.key == section);
                match section.map(|section| section.media_type.as_str()) {
                    Some("movie") => (MOVIE, 0),
                    Some("show") => (SHOW, 0),
                    _ => return Err(Failure::invalid("Plex library is no longer available")),
                }
            }
            Some(cursor) => cursor
                .split_once(':')
                .and_then(|(media_type, start)| {
                    Some((media_type.parse().ok()?, start.parse().ok()?))
                })
                .ok_or_else(|| Failure::invalid("invalid Plex cursor"))?,
        };
        let page: MetadataContainer = client
            .get_container_with_query(
                &format!("/library/sections/{section}/all"),
                &[
                    ("type", &media_type.to_string()),
                    ("includeGuids", "1"),
                    ("X-Plex-Container-Start", &start.to_string()),
                    ("X-Plex-Container-Size", &PAGE_SIZE.to_string()),
                ],
            )
            .await
            .map_err(native_failure)?;
        let next = start + page.metadata.len();
        let next = if !page.metadata.is_empty() && next < page.total_size {
            Some((media_type, next))
        } else {
            (SHOW..EPISODE)
                .contains(&media_type)
                .then_some((media_type + 1, 0))
        };
        Ok(ItemPage {
            items: items(&client, page.metadata).await?,
            cursor: next.map(|(media_type, start)| format!("{media_type}:{start}")),
        })
    }

    async fn write(&self, source: Key, write: Write) -> Result<WriteResult> {
        section_key(&source)?;
        let client = self.client().await?;
        let current = get(&client, &write.item).await?;
        let state = current.state.as_ref().ok_or_else(Failure::unsupported)?;
        // Plex would count another view if the item was marked again.
        if write
            .fields
            .iter()
            .all(|field| state.fields.contains(field))
        {
            return Ok(WriteResult::unchanged(current));
        }
        let query = [("key", write.item.as_str()), ("identifier", LIBRARY)];
        for field in &write.fields {
            client
                .send_with_query(Method::GET, request(field)?, &query)
                .await
                .map_err(native_failure)?;
        }
        Ok(WriteResult::applied(get(&client, &write.item).await?))
    }
}

fn section_key(source: &Key) -> Result<&str> {
    if source.namespace != mapping::KEY_NAMESPACE {
        return Err(Failure::invalid("invalid Plex library key"));
    }
    Ok(&source.value)
}

async fn get(client: &PlexClient, key: &str) -> Result<Item> {
    let missing = || Failure::invalid("Plex item no longer exists");
    let response: MetadataContainer = match client
        .get_container_with_query(
            &format!("/library/metadata/{key}"),
            &[("includeGuids", "1")],
        )
        .await
    {
        Ok(value) => value,
        Err(error) if error.status() == Some(StatusCode::NOT_FOUND) => return Err(missing()),
        Err(error) => return Err(native_failure(error)),
    };
    let item = items(client, response.metadata).await?.pop();
    item.ok_or_else(missing)
}

// Plex only sends the external IDs of a show with the show itself, so episodes need another request.
async fn items(client: &PlexClient, metadata: Vec<MediaItem>) -> Result<Vec<Item>> {
    let keys: BTreeSet<_> = metadata
        .iter()
        .filter_map(|item| item.grandparent_rating_key.as_deref())
        .collect();
    let shows = if keys.is_empty() {
        Vec::new()
    } else {
        let path = format!("/library/metadata/{}", Vec::from_iter(keys).join(","));
        let shows: MetadataContainer = client
            .get_container_with_query(&path, &[("includeGuids", "1")])
            .await
            .map_err(native_failure)?;
        shows.metadata
    };
    let items = metadata.iter().map(|item| {
        let show = item
            .grandparent_rating_key
            .as_ref()
            .and_then(|key| shows.iter().find(|show| show.rating_key == *key));
        mapping::item(item, show)
    });
    Ok(items.collect())
}

fn request(field: &FieldValue) -> Result<&'static str> {
    let kind = field.field.as_ref().and_then(|field| field.kind.as_ref());
    let value = field.value.as_ref().and_then(|value| value.kind.as_ref());
    match (kind, value) {
        (Some(field::Kind::Completed(())), Some(value::Kind::Flag(watched))) => Ok(if *watched {
            "/:/scrobble"
        } else {
            "/:/unscrobble"
        }),
        _ => Err(Failure::unsupported()),
    }
}
