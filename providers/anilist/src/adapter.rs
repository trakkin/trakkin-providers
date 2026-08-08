use std::{collections::BTreeMap, time::Duration};

use tokio::sync::RwLock;
use trakkin_provider_sdk::{
    ConfigurationField, ConfigurationValue, ContentAddress, Extent, Failure, FailureKind,
    FieldValue, Item, ItemPage, LibraryProvider, ProviderControl, Source, State, Write,
    WriteResult, async_trait,
    library::{field, value},
};

use crate::client::{AniListClient, AniListError, ENDPOINT, Entry};

const ACCESS_TOKEN: &str = "access_token";
const ANIME: &str = "anime";
const EPISODE: &str = "episode";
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

    async fn write(&self, source: &str, write: Write) -> Result<WriteResult, Failure> {
        let Session { client, .. } = self.session(source).await?;
        let missing = || Failure::invalid("AniList has no such title");
        let id = write.item.parse().map_err(|_| missing())?;
        let entry = client.lookup(&[id]).await?.pop().ok_or_else(missing)?;

        if entry.revision() != write.expected_revision {
            return Ok(WriteResult::conflicted(item(entry)));
        }

        let mut status = None;
        let mut progress = None;
        for field in write.fields {
            let kind = field.field.and_then(|field| field.kind);
            let value = field.value.and_then(|value| value.kind);
            match (kind, value) {
                (Some(field::Kind::Completed(())), Some(value::Kind::Flag(true))) => {
                    status = Some("COMPLETED");
                }
                (Some(field::Kind::Progress(axis)), Some(value::Kind::Count(count)))
                    if axis == EPISODE =>
                {
                    progress = Some(count);
                }
                _ => return Err(Failure::unsupported()),
            }
        }
        // AniList keeps a title in the plans, or on hold, when only its progress changes.
        if status.is_none() && !matches!(entry.status.as_deref(), Some("CURRENT" | "REPEATING")) {
            status = Some("CURRENT");
        }
        Ok(match client.save_entry(id, status, progress).await {
            Ok(entry) => WriteResult::applied(item(entry)),
            Err(error @ AniListError::Transport(_)) => WriteResult::uncertain(error.into()),
            Err(error) => WriteResult::rejected(error.into()),
        })
    }
}

fn items(entries: Vec<Entry>) -> impl Iterator<Item = Item> {
    // An entry appears once for its status and again in every custom list it belongs to.
    let entries: BTreeMap<_, _> = entries
        .into_iter()
        .map(|entry| (entry.media.id, entry))
        .collect();
    entries.into_values().map(item)
}

fn item(entry: Entry) -> Item {
    let revision = entry.revision();
    let Entry {
        status,
        progress,
        media,
        ..
    } = entry;
    let reference = format!("{REFERENCE_PREFIX}{}", media.id);
    let completed = matches!(status.as_deref(), Some("COMPLETED" | "REPEATING"));
    let extent = media.episodes.map(|count| Extent {
        axis: EPISODE.to_owned(),
        count,
    });
    Item {
        key: media.id.to_string(),
        title: media.title.user_preferred,
        addresses: vec![
            ContentAddress::reference(&reference),
            ContentAddress::counter(reference, EPISODE),
        ],
        extents: extent.into_iter().collect(),
        state: Some(State {
            fields: vec![
                FieldValue::completed(completed),
                FieldValue::progress(EPISODE, progress),
            ],
            revision,
        }),
        ..Default::default()
    }
}
