use serde::{Deserialize, Serialize};
use trakkin_provider_sdk::{control::async_trait, library::*};

use super::{AniListAdapter, Session, errors::native_failure, library_key};
use crate::{
    mapping::{self, ANILIST, MEDIA_TYPE, PROGRESS_AXIS},
    model::ListEntry,
};

pub(super) const NOTE_LIMIT: u32 = 6000;

#[derive(Deserialize, Serialize)]
struct Cursor {
    source: Key,
    limit: u32,
    page: u32,
}

impl Session {
    pub(super) async fn custom_lists(&self) -> Result<Vec<String>> {
        let viewer = self.client.viewer().await.map_err(native_failure)?;
        if viewer.id != self.viewer.id {
            return Err(Failure::new(
                FailureKind::Permission,
                "AniList viewer changed",
            ));
        }
        Ok(mapping::custom_lists(&viewer).to_vec())
    }
}

impl AniListAdapter {
    pub(super) async fn source(&self, key: &Key) -> Result<Session> {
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
    async fn describe(&self, source: Key) -> Result<Profile> {
        use field::Kind::*;
        let session = self.source(&source).await?;
        let mut fields = [
            Progress(PROGRESS_AXIS.into()),
            Status(()),
            Rating(()),
            Completions(()),
            Started(()),
            Finished(()),
        ]
        .into_iter()
        .map(|kind| FieldProfile {
            scale: matches!(kind, Rating(())).then(|| RatingScale {
                minimum: "0".into(),
                minimum_exclusive: true,
                maximum: "100".into(),
                step: "1".into(),
            }),
            field: Some(Field::new(kind.clone())),
            writable: true,
            clearable: matches!(kind, Rating(()) | Started(()) | Finished(())),
            ..Default::default()
        })
        .collect::<Vec<_>>();
        fields.push(FieldProfile::membership(
            "tracked",
            ListProfile {
                label: "Tracked".into(),
                semantic: Some("tracked".into()),
                ..Default::default()
            },
            true,
        ));
        fields.push(FieldProfile::membership(
            "planned",
            ListProfile {
                label: "Plan to watch".into(),
                semantic: Some("planned".into()),
                ..Default::default()
            },
            false,
        ));
        fields.extend(session.custom_lists().await?.into_iter().map(|name| {
            FieldProfile::membership(
                format!("custom:{name}"),
                ListProfile {
                    label: name,
                    removable: true,
                    ..Default::default()
                },
                true,
            )
        }));
        let capability_profiles = [false, true]
            .into_iter()
            .map(|private| {
                let mut fields = fields.clone();
                fields.push(FieldProfile {
                    field: Some(Field::new(Note(()))),
                    writable: private,
                    clearable: private,
                    note_limit: Some(NOTE_LIMIT),
                    ..Default::default()
                });
                CapabilityProfile {
                    id: mapping::entry_profile(private).into(),
                    fields,
                    creatable: !private,
                }
            })
            .collect();
        Ok(Profile {
            capability_profiles,
            lookup_namespaces: vec![ANILIST.into()],
            identity_namespaces: vec![ANILIST.into()],
            maximum_writes: 1,
            mutation: Some(MutationContract {
                checks_revision: true,
                atomic: false,
                deduplicates_operations: false,
            }),
            ..Default::default()
        })
    }

    async fn list_items(
        &self,
        source: Key,
        cursor: Option<String>,
        limit: u32,
    ) -> Result<ItemPage> {
        let session = self.source(&source).await?;
        let mut cursor = cursor
            .map(|cursor| serde_json::from_str::<Cursor>(&cursor))
            .transpose()
            .map_err(|_| Failure::invalid("invalid AniList cursor"))?
            .unwrap_or_else(|| Cursor {
                source: source.clone(),
                limit,
                page: 1,
            });
        if cursor.source != source || cursor.limit != limit || cursor.page == 0 {
            return Err(Failure::invalid("AniList cursor does not match this scan"));
        }
        let (entries, more) = session
            .client
            .library_page(session.viewer.id, cursor.page, limit)
            .await
            .map_err(native_failure)?;
        cursor.page = cursor
            .page
            .checked_add(1)
            .ok_or_else(|| Failure::invalid("too many AniList pages"))?;
        let items = entries.iter().map(item).collect::<Result<_>>()?;
        Ok(ItemPage {
            items,
            complete: !more,
            cursor: more.then(|| serde_json::to_string(&cursor).expect("cursor serializes")),
        })
    }

    async fn get_items(&self, source: Key, keys: Vec<String>) -> Result<Items> {
        let session = self.source(&source).await?;
        let mut items = Vec::with_capacity(keys.len());
        for key in keys {
            let result = match get(&session, &key).await {
                Ok(Some(item)) => ItemResult::found(item),
                Ok(None) => ItemResult::absent(key),
                Err(failure) => ItemResult::unavailable(key, failure),
            };
            items.push(result);
        }
        Ok(Items { items })
    }

    async fn lookup(&self, source: Key, references: Vec<String>) -> Result<Matches> {
        let session = self.source(&source).await?;
        let prefix = format!("{ANILIST}://media/");
        let mut matches = Vec::new();
        for reference in references {
            let result = match reference.strip_prefix(&prefix) {
                Some(key) => get(&session, key)
                    .await
                    .map(|item| item.into_iter().collect()),
                None => Err(Failure::unsupported()),
            };
            matches.push(Match::outcome(reference, result));
        }
        Ok(Matches { matches })
    }

    async fn write(&self, source: Key, writes: Vec<Write>) -> Result<Writes> {
        if writes.len() != 1 {
            return Err(Failure::invalid("expected one native write"));
        }
        let session = self.source(&source).await?;
        let mut results = Vec::with_capacity(writes.len());
        for write in writes {
            results.push(super::write::write(&session, write).await);
        }
        Ok(Writes { results })
    }
}

async fn get(session: &Session, key: &str) -> Result<Option<Item>> {
    let id = item_id(key)?;
    Ok(session
        .client
        .resolve_media(session.viewer.id, id)
        .await
        .map_err(native_failure)?
        .filter(|(native, _)| native.media_type.as_deref() == Some(MEDIA_TYPE))
        .map(|(native, entry)| mapping::item(&native, entry.as_ref())))
}

fn item(entry: &ListEntry) -> Result<Item> {
    let native = entry
        .media
        .as_ref()
        .ok_or_else(|| Failure::new(FailureKind::InvalidData, "missing AniList item"))?;
    Ok(mapping::item(native, Some(entry)))
}

pub(super) fn item_id(key: &str) -> Result<u32> {
    key.parse::<u32>()
        .ok()
        .filter(|id| (1..=i32::MAX as u32).contains(id) && id.to_string() == key)
        .ok_or_else(|| Failure::invalid("invalid AniList item key"))
}
