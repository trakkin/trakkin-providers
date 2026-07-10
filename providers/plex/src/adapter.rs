use futures_util::{
    StreamExt, TryStreamExt,
    stream::{iter, try_unfold},
};
use trakkin_provider_sdk::{Item, ItemStream, LibraryProvider, Source, Status, async_trait};

use crate::client::{Movie, PlexClient, PlexError};

pub struct PlexLibrary {
    client: PlexClient,
}

impl PlexLibrary {
    pub fn new(client: PlexClient) -> Self {
        Self { client }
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
impl LibraryProvider for PlexLibrary {
    async fn list_sources(&self) -> Result<Vec<Source>, Status> {
        let sections = self.client.sections().await?;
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
        let client = self.client.clone();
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
