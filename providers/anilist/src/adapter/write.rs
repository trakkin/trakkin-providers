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
        if !variables.contains_key("status") {
            // AniList keeps a title in the plans, or on hold, when only its progress changes.
            let status = match entry.status.as_deref() {
                Some("REPEATING") => "REPEATING",
                _ => "CURRENT",
            };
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
        (Some(Field::Completed(())), Some(Value::Flag(true))) => Ok(("status", json!("COMPLETED"))),
        _ => Err(Failure::unsupported()),
    }
}
