use std::collections::BTreeMap;

use futures_util::{
    StreamExt, TryStreamExt,
    stream::{iter, try_unfold},
};
use tokio::sync::RwLock;
use trakkin_provider_sdk::{
    ConfigurationField, ConfigurationValue, Item, ItemStream, LibraryProvider, ProviderControl,
    Source, Status, async_trait,
};

use crate::client::{AniListClient, AniListError, ENDPOINT, Entry};

const ACCESS_TOKEN: &str = "access_token";
const ANIME: &str = "anime";
const REFERENCE_PREFIX: &str = "co.anilist://media/";

pub struct AniListAdapter {
    endpoint: String,
    session: RwLock<Option<Session>>,
}

#[derive(Clone)]
struct Session {
    client: AniListClient,
    user_id: u32,
}

impl Default for AniListAdapter {
    fn default() -> Self {
        Self::with_endpoint(ENDPOINT)
    }
}

impl AniListAdapter {
    pub fn with_endpoint(endpoint: impl Into<String>) -> Self {
        Self {
            endpoint: endpoint.into(),
            session: RwLock::default(),
        }
    }

    async fn session(&self, source: &str) -> Result<Session, Status> {
        if source != ANIME {
            return Err(Status::not_found("AniList has no such library"));
        }
        self.session
            .read()
            .await
            .clone()
            .ok_or_else(|| Status::failed_precondition("the AniList connection is not open"))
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
impl ProviderControl for AniListAdapter {
    async fn describe_connection(&self) -> Result<Vec<ConfigurationField>, Status> {
        Ok(vec![ConfigurationField {
            key: ACCESS_TOKEN.to_owned(),
            display_name: "AniList access token".to_owned(),
            required: true,
            secret: true,
            placeholder: String::new(),
        }])
    }

    async fn open_connection(&self, settings: Vec<ConfigurationValue>) -> Result<(), Status> {
        let token = settings
            .iter()
            .find(|setting| setting.key == ACCESS_TOKEN)
            .ok_or_else(|| Status::invalid_argument("an AniList access token is required"))?;
        let client = AniListClient::new(&token.value, &self.endpoint)?;
        let user_id = client.viewer_id().await?;
        *self.session.write().await = Some(Session { client, user_id });
        Ok(())
    }
}

#[async_trait]
impl LibraryProvider for AniListAdapter {
    async fn list_sources(&self) -> Result<Vec<Source>, Status> {
        Ok(vec![Source {
            key: ANIME.to_owned(),
            name: "Anime".to_owned(),
        }])
    }

    async fn list_items(&self, source: &str) -> Result<ItemStream, Status> {
        let Session { client, user_id } = self.session(source).await?;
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
        let session = self.session(source).await?;
        let ids: Vec<u32> = references
            .iter()
            .filter_map(|reference| reference.strip_prefix(REFERENCE_PREFIX)?.parse().ok())
            .collect();
        Ok(items(session.client.lookup(&ids).await?).collect())
    }

    async fn complete_item(&self, source: &str, key: &str) -> Result<(), Status> {
        let session = self.session(source).await?;
        let id = key
            .parse()
            .map_err(|_| Status::not_found("AniList has no such title"))?;
        Ok(session.client.complete_entry(id).await?)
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
