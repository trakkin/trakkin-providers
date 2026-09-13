use trakkin_provider_sdk::{control::async_trait, library::*};

use super::{AniListAdapter, Session, errors::native_failure, library_key};
use crate::{
    client::AniListError,
    mapping::{self, ANILIST, PROGRESS_AXIS},
};

impl AniListAdapter {
    async fn source(&self, key: &Key) -> Result<Session> {
        let session = self.session().await?;
        if *key != library_key(session.viewer.id) {
            return Err(Failure::new(
                FailureKind::Permission,
                "unknown AniList list",
            ));
        }
        Ok(session)
    }
}

#[async_trait]
impl LibraryProvider for AniListAdapter {
    async fn list_items(&self, source: Key, cursor: Option<String>) -> Result<ItemPage> {
        let Session { client, viewer } = self.source(&source).await?;
        let chunk = match cursor {
            None => 1,
            Some(cursor) => cursor
                .parse()
                .map_err(|_| Failure::invalid("invalid AniList cursor"))?,
        };
        let (entries, more) = client
            .library_page(viewer.id, chunk)
            .await
            .map_err(native_failure)?;
        Ok(ItemPage {
            items: mapping::items(&entries),
            cursor: more.then(|| (chunk + 1).to_string()),
        })
    }

    async fn lookup(&self, source: Key, references: Vec<String>) -> Result<Vec<Item>> {
        let session = self.source(&source).await?;
        let prefix = format!("{ANILIST}://media/");
        let ids: Vec<u32> = references
            .iter()
            .filter_map(|reference| reference.strip_prefix(&prefix)?.parse().ok())
            .collect();
        let entries = session.client.lookup(&ids).await.map_err(native_failure)?;
        Ok(mapping::items(&entries))
    }

    async fn write(&self, source: Key, write: Write) -> Result<WriteResult> {
        let Session { client, .. } = self.source(&source).await?;
        let missing = || Failure::invalid("unknown AniList item");
        let id = write.item.parse().map_err(|_| missing())?;
        let entry = client
            .lookup(&[id])
            .await
            .map_err(native_failure)?
            .pop()
            .ok_or_else(missing)?;
        if entry.revision() != write.expected_revision {
            return Ok(WriteResult::conflicted(mapping::item(&entry)));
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
                    if axis == PROGRESS_AXIS =>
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
            Ok(entry) => WriteResult::applied(mapping::item(&entry)),
            Err(AniListError::Transport) => {
                WriteResult::uncertain(native_failure(AniListError::Transport))
            }
            Err(error) => WriteResult::rejected(native_failure(error)),
        })
    }
}
