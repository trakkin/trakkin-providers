use std::collections::BTreeSet;

use trakkin_provider_sdk::{control::async_trait, library::*};

use super::{PlexAdapter, errors::native_failure};
use crate::{
    client::{Metadata, PlexClient, PlexError},
    mapping,
};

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
                let sections = client.sections().await.map_err(native_failure)?;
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
        let (metadata, next) = client
            .page(section, media_type, start)
            .await
            .map_err(native_failure)?;
        let next = match next {
            Some(next) => Some((media_type, next)),
            None if (SHOW..EPISODE).contains(&media_type) => Some((media_type + 1, 0)),
            None => None,
        };
        Ok(ItemPage {
            items: items(&client, metadata).await?,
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
        for field in &write.fields {
            client
                .set_watched(&write.item, watched(field)?)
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
    let metadata = client.metadata(&[key]).await.map_err(|error| match error {
        PlexError::NotFound => missing(),
        error => native_failure(error),
    })?;
    items(client, metadata).await?.pop().ok_or_else(missing)
}

// Plex only sends the external IDs of a show with the show itself, so episodes need another request.
async fn items(client: &PlexClient, metadata: Vec<Metadata>) -> Result<Vec<Item>> {
    let keys: BTreeSet<_> = metadata
        .iter()
        .filter_map(|item| item.grandparent_rating_key.as_deref())
        .collect();
    let shows = if keys.is_empty() {
        Vec::new()
    } else {
        client
            .metadata(&Vec::from_iter(keys))
            .await
            .map_err(native_failure)?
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

fn watched(field: &FieldValue) -> Result<bool> {
    let kind = field.field.as_ref().and_then(|field| field.kind.as_ref());
    let value = field.value.as_ref().and_then(|value| value.kind.as_ref());
    match (kind, value) {
        (Some(field::Kind::Completed(())), Some(value::Kind::Flag(watched))) => Ok(*watched),
        _ => Err(Failure::unsupported()),
    }
}
