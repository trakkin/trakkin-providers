use tokio::sync::RwLock;
use trakkin_provider_sdk::{
    ConfigurationField, ConfigurationValue, Failure, FailureKind, Item, ItemPage, LibraryProvider,
    ProviderControl, Source, async_trait,
};

use crate::client::{Movie, PlexClient, PlexError};

const SERVER_URL: &str = "server_url";
const ACCESS_TOKEN: &str = "access_token";

#[derive(Default)]
pub struct PlexAdapter {
    client: RwLock<Option<PlexClient>>,
}

impl PlexAdapter {
    async fn client(&self) -> Result<PlexClient, Failure> {
        self.client
            .read()
            .await
            .clone()
            .ok_or_else(|| Failure::invalid("the Plex connection is not open"))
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
        let client = PlexClient::new(setting(SERVER_URL)?, setting(ACCESS_TOKEN)?)?;
        client.sections().await?;
        *self.client.write().await = Some(client);
        Ok(())
    }

    async fn discover_sources(&self) -> Result<Vec<Source>, Failure> {
        let sections = self.client().await?.sections().await?;
        Ok(sections
            .into_iter()
            .filter(|section| section.media_type == "movie")
            .map(|section| Source {
                key: section.key,
                display_name: section.title,
            })
            .collect())
    }
}

#[async_trait]
impl LibraryProvider for PlexAdapter {
    async fn list_items(&self, source: &str, cursor: Option<String>) -> Result<ItemPage, Failure> {
        let start = match cursor {
            None => 0,
            Some(cursor) => cursor
                .parse()
                .map_err(|_| Failure::invalid("the cursor is not a Plex offset"))?,
        };
        let (movies, next) = self.client().await?.movies(source, start).await?;
        Ok(ItemPage {
            items: movies.into_iter().map(item).collect(),
            cursor: next.map(|next| next.to_string()),
        })
    }
}

fn item(movie: Movie) -> Item {
    Item {
        key: movie.rating_key,
        title: movie.title,
        references: movie
            .guids
            .iter()
            .filter_map(|guid| reference(&guid.id))
            .collect(),
        completed: movie.view_count > 0,
    }
}

fn reference(guid: &str) -> Option<String> {
    let (scheme, id) = guid.split_once("://")?;
    match scheme {
        "imdb" => Some(format!("com.imdb://title/{id}")),
        "tmdb" => Some(format!("org.themoviedb://movie/{id}")),
        "tvdb" => Some(format!("com.thetvdb://movie/{id}")),
        _ => None,
    }
}
