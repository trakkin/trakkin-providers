use std::collections::BTreeSet;

use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use trakkin_provider_sdk::{control::async_trait, library::*};

use super::{
    PlexAdapter, PlexConnection, catalog_paths,
    errors::{native_failure, source_failure},
    next_page_offset,
};
use crate::{
    mapping,
    model::{LibrarySection, MediaItem, MetadataContainer},
};

#[derive(Deserialize, Serialize)]
struct Cursor {
    account: Key,
    section: String,
    path: usize,
    offset: usize,
}

#[async_trait]
impl LibraryProvider for PlexAdapter {
    async fn list_items(
        &self,
        source: Key,
        cursor: Option<String>,
        limit: u32,
    ) -> Result<ItemPage> {
        let limit = limit as usize;
        let connection = self.connection().await?;
        if cursor.is_none() {
            Self::load_sections(&connection)
                .await
                .map_err(native_failure)?;
        }
        let section = Self::resolve_source_section(&connection, &source)
            .await
            .map_err(source_failure)?;
        let account = connection.account_key();
        let mut cursor = cursor
            .map(|cursor| serde_json::from_str::<Cursor>(&cursor))
            .transpose()
            .map_err(|_| Failure::invalid("invalid Plex cursor"))?
            .unwrap_or_else(|| Cursor {
                account: account.clone(),
                section: section.key.clone(),
                path: 0,
                offset: 0,
            });
        let paths = catalog_paths(&section);
        if cursor.account != account || cursor.section != section.key || cursor.path >= paths.len()
        {
            return Err(Failure::invalid("Plex cursor does not match this scan"));
        }
        let (path, kind) = &paths[cursor.path];
        let mut query = vec![("includeGuids", "1")];
        if let Some(kind) = kind {
            query.push(("type", *kind));
        }
        let page: MetadataContainer = connection
            .client
            .get_container_page(path, &query, cursor.offset, limit)
            .await
            .map_err(native_failure)?;
        let returned = page.metadata.len();
        let next = next_page_offset(cursor.offset, page.offset, returned, page.total_size)
            .filter(|_| returned <= limit)
            .ok_or_else(|| Failure::new(FailureKind::InvalidData, "invalid Plex page bounds"))?;
        if returned == 0 || page.total_size.is_some_and(|total| next >= total) {
            cursor.path += 1;
            cursor.offset = 0;
        } else {
            cursor.offset = next;
        }
        if page.metadata.iter().any(|item| {
            !valid_key(&item.rating_key)
                || item
                    .library_section_id
                    .as_ref()
                    .is_some_and(|id| id != &section.key)
        }) {
            return Err(Failure::new(
                FailureKind::InvalidData,
                "Plex returned an item outside the requested library",
            ));
        }
        let items = items(&connection, page.metadata).await?;
        let done = cursor.path == paths.len();
        Ok(ItemPage {
            items,
            cursor: (!done).then(|| serde_json::to_string(&cursor).expect("cursor serializes")),
        })
    }

    async fn write(&self, source: Key, writes: Vec<Write>) -> Result<Writes> {
        if writes.len() != 1 {
            return Err(Failure::invalid("expected one native write"));
        }
        let connection = self.connection().await?;
        let section = Self::resolve_source_section(&connection, &source)
            .await
            .map_err(source_failure)?;
        let mut results = Vec::with_capacity(writes.len());
        for write in writes {
            results.push(super::write::write(&connection, &section, write).await);
        }
        Ok(Writes { results })
    }
}

pub(super) async fn get(
    connection: &PlexConnection,
    section: &LibrarySection,
    key: &str,
) -> Result<Option<Item>> {
    if !valid_key(key) {
        return Err(Failure::invalid("invalid Plex item key"));
    }
    let response: MetadataContainer = match connection
        .client
        .get_container_with_query(
            &format!("/library/metadata/{key}"),
            &[("includeGuids", "1")],
        )
        .await
    {
        Ok(value) => value,
        Err(error) if error.status() == Some(StatusCode::NOT_FOUND) => return Ok(None),
        Err(error) => return Err(native_failure(error)),
    };
    if let [item] = response.metadata.as_slice()
        && item.rating_key == key
        && item.library_section_id.as_deref() == Some(section.key.as_str())
    {
        return Ok(items(connection, response.metadata).await?.pop());
    }
    Err(Failure::new(
        FailureKind::InvalidData,
        "Plex did not confirm the item belongs to this library",
    ))
}

// Plex only sends the external IDs of a show with the show itself, so episodes need another request.
async fn items(connection: &PlexConnection, metadata: Vec<MediaItem>) -> Result<Vec<Item>> {
    let keys: BTreeSet<_> = metadata
        .iter()
        .filter_map(|item| item.grandparent_rating_key.as_deref())
        .collect();
    let shows = if keys.is_empty() {
        Vec::new()
    } else {
        let path = format!("/library/metadata/{}", Vec::from_iter(keys).join(","));
        let shows: MetadataContainer = connection
            .client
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

fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}
