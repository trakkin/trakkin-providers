use std::collections::{BTreeMap, BTreeSet};

use tokio::sync::RwLock;
use trakkin_provider_sdk::{
    ConfigurationField, ConfigurationValue, ContentAddress, Failure, FailureKind, FieldValue, Item,
    ItemPage, LibraryProvider, ProviderControl, Source, State, Write, WriteResult, async_trait,
    library::{field, value},
};

use crate::client::{Metadata, PlexClient, PlexError};

const SERVER_URL: &str = "server_url";
const ACCESS_TOKEN: &str = "access_token";

const MOVIE: u8 = 1;
const SHOW: u8 = 2;
const EPISODE: u8 = 4;

pub struct PlexAdapter {
    client_identifier: String,
    client: RwLock<Option<PlexClient>>,
}

impl PlexAdapter {
    pub fn new(process_instance_id: &str) -> Self {
        Self {
            client_identifier: format!("trakkin-{process_instance_id}"),
            client: RwLock::default(),
        }
    }

    async fn client(&self) -> Result<PlexClient, Failure> {
        self.client
            .read()
            .await
            .clone()
            .ok_or_else(|| Failure::invalid("the Plex connection is not open"))
    }

    async fn item(&self, client: &PlexClient, key: &str) -> Result<Item, Failure> {
        let metadata = client.metadata(&[key]).await?;
        let item = items(client, metadata).await?.pop();
        Ok(item.ok_or(PlexError::NotFound)?)
    }
}

impl From<PlexError> for Failure {
    fn from(error: PlexError) -> Self {
        let message = error.to_string();
        match error {
            PlexError::InvalidUrl(_) => {
                Self::invalid(message.clone()).with_field_problem(SERVER_URL, "invalid", message)
            }
            PlexError::InvalidToken(_) | PlexError::Unauthorized => Self::new(
                FailureKind::Authentication,
                message.clone(),
            )
            .with_field_problem(ACCESS_TOKEN, "rejected", message),
            PlexError::NotFound => Self::invalid(message),
            PlexError::Transport(_) => Self::new(FailureKind::Unavailable, message),
        }
    }
}

#[async_trait]
impl ProviderControl for PlexAdapter {
    async fn describe_connection(&self) -> Result<Vec<ConfigurationField>, Failure> {
        Ok(vec![
            ConfigurationField {
                key: SERVER_URL.to_owned(),
                display_name: "Server URL".to_owned(),
                required: true,
                secret: false,
                placeholder: "http://192.168.1.10:32400".to_owned(),
            },
            ConfigurationField {
                key: ACCESS_TOKEN.to_owned(),
                display_name: "Plex token".to_owned(),
                required: true,
                secret: true,
                placeholder: String::new(),
            },
        ])
    }

    async fn open_connection(&self, settings: Vec<ConfigurationValue>) -> Result<(), Failure> {
        let setting = |key| {
            settings
                .iter()
                .find(|setting| setting.key == key)
                .map(|setting| setting.value.as_str())
                .ok_or_else(|| Failure::invalid("a server URL and a token are required"))
        };
        let client = PlexClient::new(
            setting(SERVER_URL)?,
            setting(ACCESS_TOKEN)?,
            &self.client_identifier,
        )?;
        client.sections().await?;
        *self.client.write().await = Some(client);
        Ok(())
    }

    async fn discover_sources(&self) -> Result<Vec<Source>, Failure> {
        let sections = self.client().await?.sections().await?;
        Ok(sections
            .into_iter()
            .filter(|section| matches!(section.media_type.as_str(), "movie" | "show"))
            .map(|section| Source {
                key: section.key,
                display_name: section.title,
            })
            .collect())
    }
}

#[async_trait]
impl LibraryProvider for PlexAdapter {
    // Shows are listed first, then all seasons, then all episodes. The cursor holds the media type and an offset.
    async fn list_items(&self, source: &str, cursor: Option<String>) -> Result<ItemPage, Failure> {
        let client = self.client().await?;
        let (media_type, start) = match &cursor {
            None => {
                let sections = client.sections().await?;
                let section = sections.iter().find(|section| section.key == source);
                match section.map(|section| section.media_type.as_str()) {
                    Some("movie") => (MOVIE, 0),
                    Some("show") => (SHOW, 0),
                    _ => return Err(PlexError::NotFound.into()),
                }
            }
            Some(cursor) => cursor
                .split_once(':')
                .and_then(|(media_type, start)| {
                    Some((media_type.parse().ok()?, start.parse().ok()?))
                })
                .ok_or_else(|| Failure::invalid("the cursor is not a position in Plex"))?,
        };
        let (metadata, next) = client.page(source, media_type, start).await?;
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

    async fn write(&self, _: &str, write: Write) -> Result<WriteResult, Failure> {
        let client = self.client().await?;
        let current = self.item(&client, &write.item).await?;
        // Plex would count another view if the item was marked again.
        if write.fields.iter().all(|value| has(&current, value)) {
            return Ok(WriteResult::unchanged(current));
        }
        for field in write.fields {
            let kind = field.field.and_then(|field| field.kind);
            let value = field.value.and_then(|value| value.kind);
            match (kind, value) {
                (Some(field::Kind::Completed(())), Some(value::Kind::Flag(watched))) => {
                    client.set_watched(&write.item, watched).await?;
                }
                _ => return Err(Failure::unsupported()),
            }
        }
        Ok(WriteResult::applied(self.item(&client, &write.item).await?))
    }
}

fn has(item: &Item, value: &FieldValue) -> bool {
    let state = item.state.iter();
    state
        .flat_map(|state| &state.fields)
        .any(|field| field == value)
}

// Plex only sends the external IDs of a show with the show itself, so episodes need another request.
async fn items(client: &PlexClient, metadata: Vec<Metadata>) -> Result<Vec<Item>, PlexError> {
    let shows: BTreeSet<_> = metadata
        .iter()
        .filter_map(|metadata| metadata.grandparent_rating_key.as_deref())
        .collect();
    let shows = if shows.is_empty() {
        Vec::new()
    } else {
        client.metadata(&Vec::from_iter(shows)).await?
    };
    let references: BTreeMap<_, _> = shows
        .iter()
        .map(|show| (show.rating_key.as_str(), references(show, "tv", "series")))
        .collect();
    let items = metadata.into_iter().map(|metadata| {
        let show = metadata
            .grandparent_rating_key
            .as_deref()
            .and_then(|key| references.get(key));
        item(&metadata, show.map_or(&[], Vec::as_slice))
    });
    Ok(items.collect())
}

fn item(metadata: &Metadata, show: &[String]) -> Item {
    let media_type = metadata.media_type.as_str();
    let whole = |references: Vec<String>| {
        let references = references.into_iter();
        references.map(ContentAddress::reference).collect()
    };
    let addresses = match (media_type, metadata.parent_index, metadata.index) {
        ("movie", ..) => whole(references(metadata, "movie", "movie")),
        ("show", ..) => whole(references(metadata, "tv", "series")),
        ("episode", Some(season), Some(episode)) => {
            let episode = |show| format!("{show} :: episode(season={season}, episode={episode})");
            let selections = show.iter().map(episode);
            selections.map(ContentAddress::selection).collect()
        }
        _ => Vec::new(),
    };
    let watchable = matches!(media_type, "movie" | "episode");
    Item {
        key: metadata.rating_key.clone(),
        parent: metadata.parent_rating_key.clone(),
        title: metadata.title.clone(),
        order: metadata.index.map(i64::from).into_iter().collect(),
        addresses,
        state: watchable.then(|| State {
            fields: vec![FieldValue::completed(metadata.view_count > 0)],
            revision: None,
        }),
        ..Default::default()
    }
}

// TMDB and TVDB number films and shows separately.
fn references(metadata: &Metadata, tmdb: &str, tvdb: &str) -> Vec<String> {
    let guids = metadata.guids.iter();
    guids
        .filter_map(|guid| match guid.id.split_once("://")? {
            ("imdb", id) => Some(format!("com.imdb://title/{id}")),
            ("tmdb", id) => Some(format!("org.themoviedb://{tmdb}/{id}")),
            ("tvdb", id) => Some(format!("com.thetvdb://{tvdb}/{id}")),
            _ => None,
        })
        .collect()
}
