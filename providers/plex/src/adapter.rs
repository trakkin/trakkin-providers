use futures_util::{
    StreamExt, TryStreamExt,
    stream::{iter, try_unfold},
};
use tokio::sync::RwLock;
use trakkin_provider_sdk::{
    ConfigurationField, ConfigurationValue, Item, ItemStream, LibraryProvider, ProviderControl,
    Source, Status, async_trait,
};

use crate::client::{Movie, PlexClient, PlexError};

const SERVER_URL: &str = "server_url";
const ACCESS_TOKEN: &str = "access_token";

#[derive(Default)]
pub struct PlexAdapter {
    client: RwLock<Option<PlexClient>>,
}

impl PlexAdapter {
    async fn client(&self) -> Result<PlexClient, Status> {
        self.client
            .read()
            .await
            .clone()
            .ok_or_else(|| Status::failed_precondition("the Plex connection is not open"))
    }
}

impl From<PlexError> for Status {
    fn from(error: PlexError) -> Self {
        let message = error.to_string();
        match error {
            PlexError::InvalidUrl(_) => Self::invalid_argument(message),
            PlexError::InvalidToken(_) | PlexError::Unauthorized => Self::unauthenticated(message),
            PlexError::NotFound => Self::not_found(message),
            PlexError::Transport(_) => Self::unavailable(message),
        }
    }
}

#[async_trait]
impl ProviderControl for PlexAdapter {
    async fn describe_connection(&self) -> Result<Vec<ConfigurationField>, Status> {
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

    async fn open_connection(&self, settings: Vec<ConfigurationValue>) -> Result<(), Status> {
        let setting = |key| {
            settings
                .iter()
                .find(|setting| setting.key == key)
                .map(|setting| setting.value.as_str())
                .ok_or_else(|| Status::invalid_argument("a server URL and a token are required"))
        };
        let client = PlexClient::new(setting(SERVER_URL)?, setting(ACCESS_TOKEN)?)?;
        client.sections().await?;
        *self.client.write().await = Some(client);
        Ok(())
    }
}

#[async_trait]
impl LibraryProvider for PlexAdapter {
    async fn list_sources(&self) -> Result<Vec<Source>, Status> {
        let sections = self.client().await?.sections().await?;
        Ok(sections
            .into_iter()
            .filter(|section| section.media_type == "movie")
            .map(|section| Source {
                key: section.key,
                name: section.title,
            })
            .collect())
    }

    async fn list_items(&self, source: &str) -> Result<ItemStream, Status> {
        let client = self.client().await?;
        let section = source.to_owned();
        let pages = try_unfold(Some(0), move |start| {
            let client = client.clone();
            let section = section.clone();
            async move {
                let Some(start) = start else {
                    return Ok::<_, Status>(None);
                };
                let (movies, next) = client.movies(&section, start).await?;
                Ok(Some((movies.into_iter().map(item), next)))
            }
        });
        Ok(pages
            .map_ok(|items| iter(items).map(Ok))
            .try_flatten()
            .boxed())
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
