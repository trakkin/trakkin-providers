use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use trakkin_provider_sdk::{control::async_trait, library::*};

use super::{MyAnimeListAdapter, Session, write};
use crate::{
    client::Error,
    mapping::{self, NAMESPACE},
    model::Domain,
};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Cursor {
    source: Key,
    limit: u32,
    offset: u32,
    previous: String,
}

#[async_trait]
impl LibraryProvider for MyAnimeListAdapter {
    async fn describe(&self, source: Key) -> Result<Profile> {
        use field::Kind::*;
        let (_, domain) = self.source(&source).await?;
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
                writable: !matches!(kind, Started(()) | Finished(())),
                clearable: matches!(kind, Rating(())),
                scale: matches!(kind, Rating(())).then(|| RatingScale {
                    minimum: "0".into(),
                    minimum_exclusive: true,
                    maximum: "10".into(),
                    step: "1".into(),
                }),
                field: Some(Field::new(kind)),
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
                    Domain::Anime => "Plan to watch",
                    Domain::Manga => "Plan to read",
                }
                .into(),
                semantic: Some("planned".into()),
                ..Default::default()
            },
            false,
        ));
        fields.push(FieldProfile {
            field: Some(Field::new(Note(()))),
            ..Default::default()
        });
        Ok(Profile {
            capability_profiles: vec![CapabilityProfile {
                id: domain.profile_id().into(),
                fields,
                removable: true,
                creatable: true,
                append_history: false,
            }],
            lookup_namespaces: vec![NAMESPACE.into()],
            identity_namespaces: vec![NAMESPACE.into()],
            maximum_writes: 1,
            mutation: Some(MutationContract {
                checks_revision: true,
                atomic: false,
                deduplicates_operations: false,
            }),
            write_effects: vec![WriteEffect {
                write: Channel::Status.into(),
                description:
                    "may change planning list membership, progress, dates and completion counts"
                        .into(),
                affects: vec![
                    Channel::Progress.into(),
                    Channel::Completions.into(),
                    Channel::Dates.into(),
                    Channel::Membership.into(),
                ],
            }],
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
        if !(1..=MAXIMUM_PAGE_SIZE).contains(&limit) {
            return Err(Failure::invalid("Invalid MyAnimeList page size"));
        }
        let cursor = cursor
            .map(|raw| serde_json::from_str::<Cursor>(&raw))
            .transpose()
            .map_err(|_| Failure::invalid("Invalid MyAnimeList cursor"))?;
        if cursor
            .as_ref()
            .is_some_and(|c| c.source != source || c.limit != limit || c.offset == 0)
        {
            return Err(Failure::invalid(
                "MyAnimeList cursor does not match this scan",
            ));
        }
        let offset = cursor.as_ref().map_or(0, |c| c.offset);
        let page = session.list(domain, offset, limit).await?;
        let more = page.paging.next.is_some();
        if page.data.len() > limit as usize || more && page.data.is_empty() {
            return Err(Error::InvalidResponse.into());
        }
        let mut ids = HashSet::new();
        let mut signature = Sha256::new();
        let mut items = Vec::with_capacity(page.data.len());
        for entry in page.data {
            if !ids.insert(entry.node.id) {
                return Err(Error::InvalidResponse.into());
            }
            signature.update(entry.node.id.to_le_bytes());
            items.push(mapping::item(
                domain,
                &entry.node,
                Some(&entry.list_status),
            )?);
        }
        let previous = hex::encode(signature.finalize());
        if cursor.is_some_and(|c| c.previous == previous) {
            return Err(Error::InvalidResponse.into());
        }
        let offset = offset
            .checked_add(items.len() as u32)
            .ok_or(Error::InvalidResponse)?;
        Ok(ItemPage {
            items,
            complete: !more,
            cursor: more.then(|| {
                serde_json::to_string(&Cursor {
                    source,
                    limit,
                    offset,
                    previous,
                })
                .expect("cursor serializes")
            }),
        })
    }

    async fn get_items(&self, source: Key, keys: Vec<String>) -> Result<Items> {
        let (session, domain) = self.source(&source).await?;
        let mut items = Vec::with_capacity(keys.len());
        for key in keys {
            items.push(match get(&session, domain, &key).await {
                Ok(Some(item)) => ItemResult::found(item),
                Ok(None) => ItemResult::absent(key),
                Err(failure) => ItemResult::unavailable(key, failure),
            });
        }
        Ok(Items { items })
    }

    async fn lookup(&self, source: Key, references: Vec<String>) -> Result<Matches> {
        let (session, domain) = self.source(&source).await?;
        let prefix = format!("{NAMESPACE}://{}/", domain.slug());
        let mut matches = Vec::with_capacity(references.len());
        for reference in references {
            let result = match reference.strip_prefix(&prefix) {
                Some(key) => get(&session, domain, key)
                    .await
                    .map(|item| item.into_iter().collect()),
                None => Err(Failure::unsupported()),
            };
            matches.push(Match::outcome(reference, result));
        }
        Ok(Matches { matches })
    }

    async fn write(&self, source: Key, mut writes: Vec<Write>) -> Result<Writes> {
        let [write] = writes.as_mut_slice() else {
            return Err(Failure::invalid("Expected one MyAnimeList write"));
        };
        let _guard = self.writes.lock().await;
        let (session, domain) = self.source(&source).await?;
        let result = write::execute(&session, domain, write)
            .await
            .unwrap_or_else(|failure| WriteResult::rejected(write.item.clone(), failure));
        Ok(Writes {
            results: vec![result],
        })
    }
}

async fn get(session: &Session, domain: Domain, key: &str) -> Result<Option<Item>> {
    session
        .media(domain, item_id(key)?)
        .await?
        .map(|media| mapping::item(domain, &media, media.my_list_status.as_ref()))
        .transpose()
}

pub(super) fn item_id(key: &str) -> Result<u32> {
    key.parse::<u32>()
        .ok()
        .filter(|id| *id > 0 && id.to_string() == key)
        .ok_or_else(|| Failure::invalid("Invalid MyAnimeList item key"))
}
