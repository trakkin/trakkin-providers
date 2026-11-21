use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use trakkin_provider_sdk::{control::async_trait, library::*};

use super::{
    PlexAdapter, PlexConnection, catalog_paths,
    episode_address::SeriesAddresses,
    errors::{native_failure, source_failure},
    next_page_offset,
};
use crate::{
    capabilities::Capabilities,
    mapping,
    model::{LibrarySection, MediaItem, MetadataContainer},
};

// Each page also looks up its shows within a fixed time.
const PAGE_SIZE: u32 = 64;

#[derive(Deserialize, Serialize)]
struct Cursor {
    account: Key,
    section: String,
    path: usize,
    offset: usize,
    complete: bool,
}

#[async_trait]
impl LibraryProvider for PlexAdapter {
    async fn describe(&self, source: Key) -> Result<Profile> {
        let connection = self.connection().await?;
        let section = Self::resolve_source_section(&connection, &source)
            .await
            .map_err(source_failure)?;
        Ok(Profile {
            identity_namespaces: vec![mapping::LOCAL_NAMESPACE.into()],
            capability_profiles: Capabilities::for_section(&section.media_type)
                .map(Capabilities::profile)
                .collect(),
            maximum_writes: 1,
            mutation: Some(MutationContract {
                checks_revision: true,
                atomic: false,
                deduplicates_operations: false,
            }),
            list_events: connection.user_id.is_some(),
            write_events: connection.community.is_some(),
            watch: connection.user_id.is_some(),
            callbacks: connection.webhook_account.is_some(),
            write_effects: vec![
                WriteEffect {
                    write: Channel::Progress.into(),
                    description: "may record plays and change completion counts".into(),
                    affects: vec![Channel::Completions.into(), Channel::History.into()],
                },
                WriteEffect {
                    write: Channel::History.into(),
                    description: "may change progress and completion counts".into(),
                    affects: vec![Channel::Progress.into(), Channel::Completions.into()],
                },
            ],
            ..Default::default()
        })
    }

    async fn list_items(
        &self,
        source: Key,
        cursor: Option<String>,
        limit: u32,
    ) -> Result<ItemPage> {
        let limit = limit.min(PAGE_SIZE) as usize;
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
                complete: true,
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
            cursor.complete &= page.total_size.is_some();
            cursor.path += 1;
            cursor.offset = 0;
        } else {
            cursor.offset = next;
        }
        if page.metadata.iter().any(|item| {
            !valid_key(&item.rating_key)
                || !supports_item(&section, item)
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
        let addresses = SeriesAddresses::read(&connection, &section, &page.metadata).await;
        let server = &connection.server.machine_identifier;
        let items = page
            .metadata
            .iter()
            .map(|item| mapping::item(item, server, addresses.address(item)))
            .collect();
        let done = cursor.path == paths.len();
        Ok(ItemPage {
            items,
            complete: done && cursor.complete,
            cursor: (!done).then(|| serde_json::to_string(&cursor).expect("cursor serializes")),
        })
    }

    async fn get_items(&self, source: Key, keys: Vec<String>) -> Result<Items> {
        let connection = self.connection().await?;
        let section = Self::resolve_source_section(&connection, &source)
            .await
            .map_err(source_failure)?;
        let mut observed = Vec::with_capacity(keys.len());
        for key in keys {
            let item = get_native(&connection, &section, &key).await;
            observed.push((key, item));
        }
        let addresses = SeriesAddresses::read(
            &connection,
            &section,
            observed
                .iter()
                .filter_map(|(_, result)| result.as_ref().ok()?.as_ref()),
        )
        .await;
        let server = &connection.server.machine_identifier;
        let items = observed
            .into_iter()
            .map(|(key, result)| match result {
                Ok(Some(item)) => {
                    ItemResult::found(mapping::item(&item, server, addresses.address(&item)))
                }
                Ok(None) => ItemResult::absent(key),
                Err(error) => ItemResult::unavailable(key, error),
            })
            .collect();
        Ok(Items { items })
    }

    async fn get_event(&self, source: Key, item: String, native_id: String) -> Result<Event> {
        let connection = self.connection().await?;
        let section = Self::resolve_source_section(&connection, &source)
            .await
            .map_err(source_failure)?;
        super::community::get_event(&connection, &section, item, native_id).await
    }

    async fn list_events(
        &self,
        source: Key,
        cursor: Option<String>,
        limit: u32,
        since: Option<trakkin_provider_sdk::Timestamp>,
        replay_cursor: Option<String>,
    ) -> Result<EventPage> {
        if replay_cursor.is_some() {
            return Err(Failure::unsupported());
        }
        self.history(source, cursor, limit, since).await
    }

    async fn watch(&self, source: Key, _: Option<String>) -> Result<SignalStream> {
        self.signals(source).await
    }

    async fn callback(&self, request: CallbackRequest) -> Result<CallbackResponse> {
        self.webhook(request).await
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
            results.push(if write.event.is_none() {
                super::write::write(&connection, &section, write).await
            } else {
                super::community::append(&connection, &section, write).await
            });
        }
        Ok(Writes { results })
    }
}

pub(super) async fn get(
    connection: &PlexConnection,
    section: &LibrarySection,
    key: &str,
) -> Result<Option<Item>> {
    let Some(item) = get_native(connection, section, key).await? else {
        return Ok(None);
    };
    Ok(Some(map_item(connection, section, &item).await))
}

pub(super) async fn map_item(
    connection: &PlexConnection,
    section: &LibrarySection,
    item: &MediaItem,
) -> Item {
    let addresses = SeriesAddresses::read(connection, section, [item]).await;
    mapping::item(
        item,
        &connection.server.machine_identifier,
        addresses.address(item),
    )
}

pub(super) async fn get_native(
    connection: &PlexConnection,
    section: &LibrarySection,
    key: &str,
) -> Result<Option<MediaItem>> {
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
        && supports_item(section, item)
        && item.library_section_id.as_deref() == Some(section.key.as_str())
    {
        return Ok(Some(item.clone()));
    }
    Err(Failure::new(
        FailureKind::InvalidData,
        "Plex did not confirm the item belongs to this library",
    ))
}

fn supports_item(section: &LibrarySection, item: &MediaItem) -> bool {
    let capabilities = Capabilities::for_item(&item.media_type);
    !item.media_type.trim().is_empty()
        && Capabilities::for_section(&section.media_type).any(|profile| profile == capabilities)
}

pub(super) fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}
