use std::collections::BTreeMap;

use serde_json::{Map, Value as Json, json};
use trakkin_provider_sdk::library::*;

use super::{Session, errors::native_failure};
use crate::{
    client::AniListError,
    mapping::{self, MediaDomain},
    model::ListEntry,
};

pub(super) async fn write(session: &Session, domain: MediaDomain, write: Write) -> WriteResult {
    if write.event.is_some()
        || (write.fields.is_empty() != (write.operation() == Operation::Remove))
    {
        return WriteResult::rejected(write.item, Failure::unsupported());
    }
    let key = write.item.clone();
    match execute(session, domain, write).await {
        Ok(result) => result,
        Err(error) => WriteResult::rejected(key, error),
    }
}

async fn execute(session: &Session, domain: MediaDomain, write: Write) -> Result<WriteResult> {
    let id = super::library::item_id(&write.item)?;
    let (native, entry) = session
        .client
        .resolve_media(session.viewer.id, id)
        .await
        .map_err(native_failure)?
        .filter(|(native, _)| native.media_type.as_deref() == Some(domain.native_type()))
        .ok_or_else(|| Failure::invalid("unknown AniList item"))?;
    let before = mapping::item(domain, &native, entry.as_ref());
    let state = before.state.as_ref().expect("AniList items carry state");
    if let Some(revision) = &write.expected_revision
        && Some(revision) != state.revision.as_ref()
    {
        return Ok(WriteResult::conflicted(before));
    }
    if write.operation() == Operation::Remove {
        let Some(entry) = entry else {
            return Ok(WriteResult::unchanged(before));
        };
        if write.expected_revision.is_none() || entry.private == Some(true) {
            return Err(Failure::unsupported());
        }
        if let Err(error) = session.client.remove_entry(entry.id).await {
            return Ok(WriteResult::uncertain(write.item, native_failure(error)));
        }
        return Ok(
            match session.client.resolve_media(session.viewer.id, id).await {
                Ok(Some((media, None)))
                    if media.id == id
                        && media.media_type.as_deref() == Some(domain.native_type()) =>
                {
                    WriteResult::applied(mapping::item(domain, &media, None))
                }
                _ => WriteResult::uncertain(
                    write.item,
                    Failure::new(
                        FailureKind::InvalidData,
                        "AniList did not confirm entry removal",
                    ),
                ),
            },
        );
    }
    if entry.is_some() && write.operation() == Operation::Create {
        return Ok(WriteResult::conflicted(before));
    }
    if entry.is_none() && write.operation() != Operation::Create {
        return Err(Failure::invalid("entry creation was not requested"));
    }
    let mut variables = variables(session, domain, &before, entry.as_ref(), &write.fields).await?;
    if variables.is_empty() && entry.is_some() {
        return Ok(WriteResult::unchanged(before));
    }
    if let Some(entry) = &entry {
        variables.insert("id".into(), json!(entry.id));
        if (variables.contains_key("progress") || variables.contains_key("progressVolumes"))
            && !variables.contains_key("status")
            && let Some(status) = entry.status.as_ref()
        {
            variables.insert("status".into(), json!(status));
        }
    } else {
        variables.insert("mediaId".into(), json!(id));
        if !variables.contains_key("status") {
            let active = ["progress", "progressVolumes"].into_iter().any(|key| {
                variables
                    .get(key)
                    .and_then(Json::as_u64)
                    .is_some_and(|count| count > 0)
            });
            variables.insert(
                "status".into(),
                json!(if active { "CURRENT" } else { "PLANNING" }),
            );
        }
    }
    let saved = session
        .client
        .save_state(session.viewer.id, Json::Object(variables))
        .await;
    Ok(match saved {
        Ok(entry) if entry.media_id == id => {
            let item = mapping::item(domain, &native, Some(&entry));
            if confirmed(&entry, &item, &write.fields) {
                WriteResult::applied(item)
            } else {
                WriteResult::uncertain(
                    write.item,
                    Failure::new(
                        FailureKind::InvalidData,
                        "AniList did not confirm the requested changes",
                    ),
                )
            }
        }
        Ok(_) => WriteResult::uncertain(
            write.item,
            Failure::new(
                FailureKind::InvalidData,
                "AniList returned a different item",
            ),
        ),
        Err(error @ (AniListError::Deadline | AniListError::QuotaHold(_))) => {
            WriteResult::rejected(write.item, native_failure(error))
        }
        Err(error) => WriteResult::uncertain(write.item, native_failure(error)),
    })
}

fn confirmed(entry: &ListEntry, item: &Item, fields: &[FieldValue]) -> bool {
    let Some(state) = &item.state else {
        return false;
    };
    fields.iter().all(
        |change| match change.field.as_ref().and_then(|f| f.kind.as_ref()) {
            Some(field::Kind::Note(())) if !entry.can_write_notes() => false,
            Some(field::Kind::Note(()) | field::Kind::Membership(_)) => {
                state.fields.iter().any(|value| value.confirms(change))
            }
            _ => true,
        },
    )
}

async fn variables(
    session: &Session,
    domain: MediaDomain,
    item: &Item,
    entry: Option<&ListEntry>,
    fields: &[FieldValue],
) -> Result<Map<String, Json>> {
    let state = item.state.as_ref().expect("AniList items carry state");
    let mut variables = Map::new();
    let mut changes = BTreeMap::new();
    for field in fields {
        let kind = field.field.as_ref().and_then(|f| f.kind.as_ref());
        if let Some(field::Kind::Membership(list)) = kind {
            let Some(value::Kind::Flag(member)) =
                field.value.as_ref().and_then(|v| v.kind.as_ref())
            else {
                return Err(Failure::unsupported());
            };
            if list == "tracked" && *member {
                continue;
            }
            let name = list
                .strip_prefix("custom:")
                .ok_or_else(Failure::unsupported)?;
            if entry.is_none() && !member {
                return Err(Failure::unsupported());
            }
            if !state.fields.iter().any(|old| old.confirms(field)) {
                changes.insert(name, *member);
            }
            continue;
        }
        if state.fields.iter().any(|old| old.confirms(field)) {
            continue;
        }
        if matches!(kind, Some(field::Kind::Note(()))) {
            if !entry.is_some_and(ListEntry::can_write_notes) {
                return Err(Failure::unsupported());
            }
            variables.insert("private".into(), json!(true));
        }
        let (key, value) = variable(domain, item, field)?;
        variables.insert(key.into(), value);
    }
    if !changes.is_empty() {
        let lists = updated_lists(session, domain, entry, changes).await?;
        variables.insert("customLists".into(), json!(lists));
    }
    Ok(variables)
}

async fn updated_lists(
    session: &Session,
    domain: MediaDomain,
    entry: Option<&ListEntry>,
    changes: BTreeMap<&str, bool>,
) -> Result<Vec<String>> {
    let mut lists = match entry {
        Some(entry) => entry
            .custom_lists
            .clone()
            .ok_or_else(Failure::unsupported)?,
        None => session
            .custom_lists(domain)
            .await?
            .into_iter()
            .map(|name| (name, false))
            .collect(),
    };
    for (name, member) in changes {
        *lists.get_mut(name).ok_or_else(Failure::unsupported)? = member;
    }
    Ok(lists
        .into_iter()
        .filter_map(|(name, member)| member.then_some(name))
        .collect())
}

fn variable(domain: MediaDomain, item: &Item, value: &FieldValue) -> Result<(&'static str, Json)> {
    use field::Kind as Field;
    use value::Kind as Value;
    let field = value.field.as_ref().and_then(|field| field.kind.as_ref());
    let value = value.value.as_ref().and_then(|value| value.kind.as_ref());
    match (field, value) {
        (Some(Field::Progress(axis)), Some(Value::Count(count))) if *count <= i32::MAX as u32 => {
            if item
                .extents
                .iter()
                .any(|extent| extent.axis == *axis && extent.complete && *count > extent.count)
            {
                return Err(Failure::invalid(
                    "progress exceeds AniList's finalized extent",
                ));
            }
            let axis = domain
                .axes()
                .iter()
                .find(|candidate| candidate.name() == axis)
                .ok_or_else(Failure::unsupported)?;
            Ok((axis.mutation_variable(), json!(count)))
        }
        (Some(Field::Rating(())), Some(Value::Rating(rating))) => {
            let rating = rating
                .parse::<u32>()
                .ok()
                .filter(|rating| (1..=100).contains(rating))
                .ok_or_else(|| {
                    Failure::invalid("AniList rating must be an integer from 1 through 100")
                })?;
            Ok(("scoreRaw", json!(rating)))
        }
        (Some(Field::Note(())), Some(Value::Text(text)))
            if text.chars().count() <= super::library::NOTE_LIMIT as usize =>
        {
            Ok(("notes", json!(text)))
        }
        (Some(Field::Note(())), None) => Ok(("notes", json!(""))),
        (Some(Field::Rating(())), None) => Ok(("scoreRaw", json!(0))),
        (Some(Field::Status(())), Some(Value::Status(status))) => {
            Ok(("status", json!(mapping::native_status(*status)?)))
        }
        (Some(Field::Completions(())), Some(Value::Count(total))) => {
            let repeats = total
                .checked_sub(1)
                .filter(|repeats| *repeats <= 1000)
                .ok_or_else(|| {
                    Failure::invalid("AniList cannot represent this total completion count")
                })?;
            let has_completed = item.state.as_ref().is_some_and(|state| state.fields.iter().any(|field| {
                matches!(field.field.as_ref().and_then(|field| field.kind.as_ref()), Some(Field::Completions(())))
                    && matches!(field.value.as_ref().and_then(|value| value.kind.as_ref()), Some(Value::Count(count)) if *count > 0)
            }));
            if !has_completed {
                return Err(Failure::invalid(
                    "AniList has not confirmed the first completion",
                ));
            }
            Ok(("repeat", json!(repeats)))
        }
        (Some(Field::Started(()) | Field::Finished(())), value) => {
            let key = if matches!(field, Some(Field::Started(()))) {
                "startedAt"
            } else {
                "completedAt"
            };
            let date = match value {
                Some(Value::Moment(Moment {
                    kind: Some(moment::Kind::Date(date)),
                })) => json!({ "year": date.year, "month": date.month, "day": date.day }),
                None => json!({ "year": null, "month": null, "day": null }),
                _ => return Err(Failure::unsupported()),
            };
            Ok((key, date))
        }
        _ => Err(Failure::unsupported()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ListEntry, Media};

    #[test]
    fn completions_include_the_first_pass_only_when_established() {
        let media: Media = serde_json::from_value(
            json!({"id":30,"type":"ANIME","status":"FINISHED","episodes":12}),
        )
        .unwrap();
        let domain = MediaDomain::Anime;
        let state = |status, repeat| {
            let entry: ListEntry = serde_json::from_value(json!({
                "id":10,"userId":20,"mediaId":30,"status":status,"repeat":repeat,"progress":2
            }))
            .unwrap();
            mapping::item(domain, &media, Some(&entry))
        };
        let completion =
            |count| FieldValue::new(field::Kind::Completions(()), value::Kind::Count(count));
        let observed = |item: &Item, count| {
            item.state
                .as_ref()
                .unwrap()
                .fields
                .iter()
                .any(|v| v.confirms(&completion(count)))
        };
        let first = state("COMPLETED", 0);
        assert!(observed(&first, 1));
        assert_eq!(
            variable(domain, &first, &completion(1)).unwrap(),
            ("repeat", json!(0))
        );
        assert_eq!(
            variable(domain, &first, &completion(3)).unwrap(),
            ("repeat", json!(2))
        );
        assert!(variable(domain, &first, &completion(0)).is_err());
        let unknown = state("CURRENT", 0);
        assert!(!observed(&unknown, 0) && !observed(&unknown, 1));
        assert!(variable(domain, &unknown, &completion(1)).is_err());
        assert!(observed(&state("REPEATING", 2), 3));
    }
}
