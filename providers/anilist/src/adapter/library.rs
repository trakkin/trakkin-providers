use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use trakkin_provider_sdk::{control::async_trait, library::*};

use super::{AniListAdapter, Session, errors::native_failure, library_domain};
use crate::{
    mapping::{self, ANILIST, MYANIMELIST, MediaDomain},
    model::ListEntry,
};

pub(super) const NOTE_LIMIT: u32 = 6000;

#[derive(Deserialize, Serialize)]
struct Cursor {
    source: Key,
    limit: u32,
    page: u32,
    previous: Option<String>,
}

impl Session {
    pub(super) async fn custom_lists(&self, domain: MediaDomain) -> Result<Vec<String>> {
        let viewer = self.client.viewer().await.map_err(native_failure)?;
        if viewer.id != self.viewer.id {
            return Err(Failure::new(
                FailureKind::Permission,
                "AniList viewer changed",
            ));
        }
        Ok(domain.custom_lists(&viewer).to_vec())
    }
}

impl AniListAdapter {
    pub(super) async fn source(&self, key: &Key) -> Result<(Session, MediaDomain)> {
        let session = self.session().await?;
        let domain = library_domain(key, session.viewer.id)
            .ok_or_else(|| Failure::new(FailureKind::Permission, "unknown AniList list"))?;
        Ok((session, domain))
    }
}

#[async_trait]
impl LibraryProvider for AniListAdapter {
    async fn describe(&self, source: Key) -> Result<Profile> {
        use field::Kind::*;
        let (session, domain) = self.source(&source).await?;
        let mut fields = domain
            .axes()
            .iter()
            .map(|axis| Progress(axis.name().into()))
            .chain([
                Status(()),
                Rating(()),
                Completions(()),
                Started(()),
                Finished(()),
            ])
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
                label: match domain {
                    MediaDomain::Anime => "Plan to watch",
                    MediaDomain::Manga => "Plan to read",
                }
                .into(),
                semantic: Some("planned".into()),
                ..Default::default()
            },
            false,
        ));
        fields.extend(session.custom_lists(domain).await?.into_iter().map(|name| {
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
                    id: domain.entry_profile(private),
                    fields,
                    removable: !private,
                    creatable: !private,
                    append_history: false,
                }
            })
            .collect();
        Ok(Profile {
            capability_profiles,
            lookup_namespaces: vec![ANILIST.into(), MYANIMELIST.into()],
            identity_namespaces: vec![ANILIST.into()],
            maximum_writes: 1,
            mutation: Some(MutationContract {
                checks_revision: true,
                atomic: false,
                deduplicates_operations: false,
            }),
            list_events: true,
            write_effects: vec![
                WriteEffect {
                    write: Channel::Status.into(),
                    description:
                        "may change planning list membership, progress, dates and completion counts and record plays".into(),
                    affects: vec![
                        Channel::Progress.into(),
                        Channel::Dates.into(),
                        Channel::Membership.into(),
                        Channel::Completions.into(),
                        Channel::History.into(),
                    ],
                },
                WriteEffect {
                    write: Channel::Progress.into(),
                    description: "may record plays".into(),
                    affects: vec![Channel::History.into()],
                },
            ],
            ..Default::default()
        })
    }

    async fn list_items(
        &self,
        source: Key,
        cursor: Option<String>,
        limit: u32,
    ) -> Result<ItemPage> {
        let (session, domain) = self.source(&source).await?;
        let mut cursor = cursor
            .map(|cursor| serde_json::from_str::<Cursor>(&cursor))
            .transpose()
            .map_err(|_| Failure::invalid("invalid AniList cursor"))?
            .unwrap_or_else(|| Cursor {
                source: source.clone(),
                limit,
                page: 1,
                previous: None,
            });
        if cursor.source != source || cursor.limit != limit || cursor.page == 0 {
            return Err(Failure::invalid("AniList cursor does not match this scan"));
        }
        let (entries, more) = session
            .client
            .library_page(session.viewer.id, domain.native_type(), cursor.page, limit)
            .await
            .map_err(native_failure)?;
        let mut hash = Sha256::new();
        for entry in &entries {
            hash.update(entry.id.to_le_bytes());
        }
        let signature = hex::encode(hash.finalize());
        if cursor.previous.as_ref() == Some(&signature) {
            return Err(Failure::new(
                FailureKind::InvalidData,
                "AniList returned the previous page",
            ));
        }
        cursor.page = cursor
            .page
            .checked_add(1)
            .ok_or_else(|| Failure::invalid("too many AniList pages"))?;
        cursor.previous = Some(signature);
        let items = entries
            .iter()
            .map(|entry| item(domain, entry))
            .collect::<Result<_>>()?;
        Ok(ItemPage {
            items,
            complete: !more,
            cursor: more.then(|| serde_json::to_string(&cursor).expect("cursor serializes")),
        })
    }

    async fn get_items(&self, source: Key, keys: Vec<String>) -> Result<Items> {
        let (session, domain) = self.source(&source).await?;
        let mut items = Vec::with_capacity(keys.len());
        for key in keys {
            let result = match get(&session, domain, &key).await {
                Ok(Some(item)) => ItemResult::found(item),
                Ok(None) => ItemResult::absent(key),
                Err(failure) => ItemResult::unavailable(key, failure),
            };
            items.push(result);
        }
        Ok(Items { items })
    }

    async fn lookup(&self, source: Key, references: Vec<String>) -> Result<Matches> {
        let (session, domain) = self.source(&source).await?;
        let native_prefix = format!("{ANILIST}://media/");
        let mal_prefix = format!("{MYANIMELIST}://{}/", domain.slug());
        let mut matches = Vec::new();
        for reference in references {
            let result = async {
                let found = if let Some(key) = reference.strip_prefix(&native_prefix) {
                    get(&session, domain, key).await?
                } else if let Some(key) = reference.strip_prefix(&mal_prefix) {
                    let id = item_id(key)?;
                    session
                        .client
                        .lookup_media(session.viewer.id, id, Some(domain.native_type()))
                        .await
                        .map_err(native_failure)?
                        .map(|(native, entry)| mapping::item(domain, &native, entry.as_ref()))
                } else {
                    return Err(Failure::unsupported());
                };

                Ok(found.into_iter().collect())
            }
            .await;
            matches.push(Match::outcome(reference, result));
        }
        Ok(Matches { matches })
    }

    async fn list_events(
        &self,
        source: Key,
        cursor: Option<String>,
        limit: u32,
        since: Option<trakkin_provider_sdk::Timestamp>,
        replay_cursor: Option<String>,
    ) -> Result<EventPage> {
        if replay_cursor.is_some() {
            return Err(Failure::unsupported());
        }
        self.history(source, cursor, limit, since).await
    }

    async fn write(&self, source: Key, writes: Vec<Write>) -> Result<Writes> {
        if writes.len() != 1 {
            return Err(Failure::invalid("expected one native write"));
        }
        let (session, domain) = self.source(&source).await?;
        let mut results = Vec::with_capacity(writes.len());
        for write in writes {
            results.push(super::write::write(&session, domain, write).await);
        }
        Ok(Writes { results })
    }
}

async fn get(session: &Session, domain: MediaDomain, key: &str) -> Result<Option<Item>> {
    let id = item_id(key)?;
    Ok(session
        .client
        .resolve_media(session.viewer.id, id)
        .await
        .map_err(native_failure)?
        .filter(|(native, _)| native.media_type.as_deref() == Some(domain.native_type()))
        .map(|(native, entry)| mapping::item(domain, &native, entry.as_ref())))
}

fn item(domain: MediaDomain, entry: &ListEntry) -> Result<Item> {
    let native = entry
        .media
        .as_ref()
        .ok_or_else(|| Failure::new(FailureKind::InvalidData, "missing AniList item"))?;
    Ok(mapping::item(domain, native, Some(entry)))
}

pub(super) fn item_id(key: &str) -> Result<u32> {
    key.parse::<u32>()
        .ok()
        .filter(|id| (1..=i32::MAX as u32).contains(id) && id.to_string() == key)
        .ok_or_else(|| Failure::invalid("invalid AniList item key"))
}
