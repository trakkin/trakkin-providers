use std::{collections::BTreeMap, time::Duration};

use tokio::sync::RwLock;
use trakkin_provider_sdk::{
    ConfigurationField, ConfigurationValue, Failure, FailureKind, Item, ItemPage, LibraryProvider,
    ProviderControl, Source, async_trait,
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

    async fn session(&self, source: &str) -> Result<Session, Failure> {
        if source != ANIME {
            return Err(Failure::invalid("AniList has no such library"));
        }
        self.session
            .read()
            .await
            .clone()
            .ok_or_else(|| Failure::invalid("the AniList connection is not open"))
    }
}

impl From<AniListError> for Failure {
    fn from(error: AniListError) -> Self {
        let message = error.to_string();
        match error {
            AniListError::InvalidToken(_) | AniListError::Unauthorized => Self::new(
                FailureKind::Authentication,
                message.clone(),
            )
            .with_field_problem(ACCESS_TOKEN, "rejected", message),
            AniListError::RateLimited(seconds) => Self::new(FailureKind::RateLimited, message)
                .with_retry_after(Duration::from_secs(seconds)),
            AniListError::Graphql(_) => Self::new(FailureKind::InvalidData, message),
            AniListError::Transport(_) => Self::new(FailureKind::Unavailable, message),
        }
    }
}

#[async_trait]
impl ProviderControl for AniListAdapter {
    async fn describe_connection(&self) -> Result<Vec<ConfigurationField>, Failure> {
        Ok(vec![ConfigurationField {
            key: ACCESS_TOKEN.to_owned(),
            display_name: "AniList access token".to_owned(),
            required: true,
            secret: true,
            placeholder: String::new(),
        }])
    }

    async fn open_connection(&self, settings: Vec<ConfigurationValue>) -> Result<(), Failure> {
        let token = settings
            .iter()
            .find(|setting| setting.key == ACCESS_TOKEN)
            .ok_or_else(|| Failure::invalid("an AniList access token is required"))?;
        let client = AniListClient::new(&token.value, &self.endpoint)?;
        let user_id = client.viewer_id().await?;
        *self.session.write().await = Some(Session { client, user_id });
        Ok(())
    }

    async fn discover_sources(&self) -> Result<Vec<Source>, Failure> {
        Ok(vec![Source {
            key: ANIME.to_owned(),
            display_name: "Anime".to_owned(),
        }])
    }
}

#[async_trait]
impl LibraryProvider for AniListAdapter {
    async fn list_items(&self, source: &str, cursor: Option<String>) -> Result<ItemPage, Failure> {
        let Session { client, user_id } = self.session(source).await?;
        let chunk = match cursor {
            None => 1,
            Some(cursor) => cursor
                .parse()
                .map_err(|_| Failure::invalid("the cursor is not an AniList chunk"))?,
        };
        let (entries, more) = client.library_page(user_id, chunk).await?;
        Ok(ItemPage {
            items: items(entries).collect(),
            cursor: more.then(|| (chunk + 1).to_string()),
        })
    }

    async fn lookup(&self, source: &str, references: &[String]) -> Result<Vec<Item>, Failure> {
        let session = self.session(source).await?;
        let ids: Vec<u32> = references
            .iter()
            .filter_map(|reference| reference.strip_prefix(REFERENCE_PREFIX)?.parse().ok())
            .collect();
        Ok(items(session.client.lookup(&ids).await?).collect())
    }

    async fn complete_item(&self, source: &str, key: &str) -> Result<(), Failure> {
        let session = self.session(source).await?;
        let id = key
            .parse()
            .map_err(|_| Failure::invalid("AniList has no such title"))?;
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
