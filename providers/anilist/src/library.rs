use std::collections::BTreeMap;

use futures_util::{
    StreamExt, TryStreamExt,
    stream::{iter, try_unfold},
};
use trakkin_provider_sdk::{Item, ItemStream, LibraryProvider, Source, Status, async_trait};

use crate::client::{AniListClient, AniListError, Entry};

const ANIME: &str = "anime";
const REFERENCE_PREFIX: &str = "co.anilist://media/";

pub struct AniListLibrary {
    client: AniListClient,
}

impl AniListLibrary {
    pub fn new(client: AniListClient) -> Self {
        Self { client }
    }
}

impl From<AniListError> for Status {
    fn from(error: AniListError) -> Self {
        let message = error.to_string();
        match error {
            AniListError::InvalidToken(_) | AniListError::Unauthorized => {
                Self::unauthenticated(message)
            }
            AniListError::RateLimited(_) => Self::resource_exhausted(message),
            AniListError::Graphql(_) => Self::internal(message),
            AniListError::Transport(_) => Self::unavailable(message),
        }
    }
}

#[async_trait]
impl LibraryProvider for AniListLibrary {
    async fn list_sources(&self) -> Result<Vec<Source>, Status> {
        Ok(vec![Source {
            key: ANIME.to_owned(),
            name: "Anime".to_owned(),
        }])
    }

    async fn list_items(&self, source: &str) -> Result<ItemStream, Status> {
        require_anime(source)?;
        let client = self.client.clone();
        let user_id = client.viewer_id().await?;
        let pages = try_unfold(Some(1), move |chunk| {
            let client = client.clone();
            async move {
                let Some(chunk) = chunk else {
                    return Ok::<_, Status>(None);
                };
                let (entries, more) = client.library_page(user_id, chunk).await?;
                Ok(Some((items(entries), more.then_some(chunk + 1))))
            }
        });
        Ok(pages
            .map_ok(|items| iter(items).map(Ok))
            .try_flatten()
            .boxed())
    }

    async fn lookup(&self, source: &str, references: &[String]) -> Result<Vec<Item>, Status> {
        require_anime(source)?;
        let ids: Vec<u32> = references
            .iter()
            .filter_map(|reference| reference.strip_prefix(REFERENCE_PREFIX)?.parse().ok())
            .collect();
        Ok(items(self.client.lookup(&ids).await?).collect())
    }

    async fn complete_item(&self, source: &str, key: &str) -> Result<(), Status> {
        require_anime(source)?;
        let id = key
            .parse()
            .map_err(|_| Status::not_found("AniList has no such title"))?;
        Ok(self.client.complete_entry(id).await?)
    }
}

fn require_anime(source: &str) -> Result<(), Status> {
    if source == ANIME {
        Ok(())
    } else {
        Err(Status::not_found("AniList has no such library"))
    }
}

fn items(entries: Vec<Entry>) -> impl Iterator<Item = Item> {
    // An entry appears once for its status and again in every custom list it belongs to.
    let entries: BTreeMap<_, _> = entries
        .into_iter()
        .map(|entry| (entry.media.id, entry))
        .collect();
    entries.into_iter().map(|(id, entry)| Item {
        key: id.to_string(),
        title: entry.media.title.user_preferred,
        references: vec![format!("{REFERENCE_PREFIX}{id}")],
        completed: matches!(entry.status.as_deref(), Some("COMPLETED" | "REPEATING")),
    })
}
