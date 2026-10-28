use serde_json::{Map, Value as Json, json};
use trakkin_provider_sdk::library::*;

use super::{Session, errors::native_failure};
use crate::mapping::{self, MEDIA_TYPE, PROGRESS_AXIS};

pub(super) async fn write(session: &Session, write: Write) -> WriteResult {
    if write.fields.is_empty() {
        return WriteResult::rejected(write.item, Failure::unsupported());
    }
    let key = write.item.clone();
    match execute(session, write).await {
        Ok(result) => result,
        Err(error) => WriteResult::rejected(key, error),
    }
}

async fn execute(session: &Session, write: Write) -> Result<WriteResult> {
    let id = super::library::item_id(&write.item)?;
    let (native, entry) = session
        .client
        .resolve_media(session.viewer.id, id)
        .await
        .map_err(native_failure)?
        .filter(|(native, _)| native.media_type.as_deref() == Some(MEDIA_TYPE))
        .ok_or_else(|| Failure::invalid("unknown AniList item"))?;
    let before = mapping::item(&native, entry.as_ref());
    let state = before.state.as_ref().expect("AniList items carry state");
    if let Some(revision) = &write.expected_revision
        && Some(revision) != state.revision.as_ref()
    {
        return Ok(WriteResult::conflicted(before));
    }
    if entry.is_some() && write.operation() == Operation::Create {
        return Ok(WriteResult::conflicted(before));
    }
    if entry.is_none() && write.operation() != Operation::Create {
        return Err(Failure::invalid("entry creation was not requested"));
    }
    let mut variables = variables(&before, &write.fields)?;
    if variables.is_empty() && entry.is_some() {
        return Ok(WriteResult::unchanged(before));
    }
    if let Some(entry) = &entry {
        variables.insert("id".into(), json!(entry.id));
        if variables.contains_key("progress")
            && !variables.contains_key("status")
            && let Some(status) = entry.status.as_ref()
        {
            variables.insert("status".into(), json!(status));
        }
    } else {
        variables.insert("mediaId".into(), json!(id));
        if !variables.contains_key("status") {
            let active = variables
                .get("progress")
                .and_then(Json::as_u64)
                .is_some_and(|count| count > 0);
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
            WriteResult::applied(mapping::item(&native, Some(&entry)))
        }
        Ok(_) => WriteResult::uncertain(
            write.item,
            Failure::new(
                FailureKind::InvalidData,
                "AniList returned a different item",
            ),
        ),
        Err(error) => WriteResult::uncertain(write.item, native_failure(error)),
    })
}

fn variables(item: &Item, fields: &[FieldValue]) -> Result<Map<String, Json>> {
    let state = item.state.as_ref().expect("AniList items carry state");
    let mut variables = Map::new();
    for field in fields {
        let kind = field.field.as_ref().and_then(|f| f.kind.as_ref());
        if let Some(field::Kind::Membership(list)) = kind {
            let member = field.value.as_ref().and_then(|v| v.kind.as_ref());
            if list == "tracked" && member == Some(&value::Kind::Flag(true)) {
                continue;
            }
            return Err(Failure::unsupported());
        }
        if state.fields.iter().any(|old| old.confirms(field)) {
            continue;
        }
        let (key, value) = variable(item, field)?;
        variables.insert(key.into(), value);
    }
    Ok(variables)
}

fn variable(item: &Item, value: &FieldValue) -> Result<(&'static str, Json)> {
    use field::Kind as Field;
    use value::Kind as Value;
    let field = value.field.as_ref().and_then(|field| field.kind.as_ref());
    let value = value.value.as_ref().and_then(|value| value.kind.as_ref());
    match (field, value) {
        (Some(Field::Progress(axis)), Some(Value::Count(count)))
            if axis == PROGRESS_AXIS && *count <= i32::MAX as u32 =>
        {
            if item
                .extents
                .iter()
                .any(|extent| extent.complete && *count > extent.count)
            {
                return Err(Failure::invalid(
                    "progress exceeds AniList's finalized extent",
                ));
            }
            Ok(("progress", json!(count)))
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
        let state = |status, repeat| {
            let entry: ListEntry = serde_json::from_value(json!({
                "id":10,"userId":20,"mediaId":30,"status":status,"repeat":repeat,"progress":2
            }))
            .unwrap();
            mapping::item(&media, Some(&entry))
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
            variable(&first, &completion(1)).unwrap(),
            ("repeat", json!(0))
        );
        assert_eq!(
            variable(&first, &completion(3)).unwrap(),
            ("repeat", json!(2))
        );
        assert!(variable(&first, &completion(0)).is_err());
        let unknown = state("CURRENT", 0);
        assert!(!observed(&unknown, 0) && !observed(&unknown, 1));
        assert!(variable(&unknown, &completion(1)).is_err());
        assert!(observed(&state("REPEATING", 2), 3));
    }
}
