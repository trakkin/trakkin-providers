use trakkin_provider_sdk::library::*;

use super::library::item_id;
use crate::{
    client::{Error, Save, Session},
    mapping,
    model::{Domain, Media},
};

pub(super) async fn execute(
    session: &Session,
    domain: Domain,
    write: &mut Write,
) -> Result<WriteResult> {
    if write.event.is_some()
        || (write.fields.is_empty() != (write.operation() == Operation::Remove))
    {
        return Err(Failure::unsupported());
    }
    let id = item_id(&write.item)?;
    normalize_ratings(&mut write.fields)?;
    let mut retry_revision = None;
    loop {
        let media = session
            .media(domain, id)
            .await?
            .ok_or_else(|| Failure::invalid("Unknown MyAnimeList item"))?;
        let before = mapping::item(domain, &media, media.my_list_status.as_ref())?;
        let state = before.state.as_ref().ok_or(Error::InvalidResponse)?;
        let expected = retry_revision.as_ref().or(write.expected_revision.as_ref());
        if expected.is_some() && expected != state.revision.as_ref() {
            return Ok(WriteResult::conflicted(before));
        }
        if write.operation() == Operation::Remove {
            if !state.tracked {
                return Ok(WriteResult::unchanged(before));
            }
            if expected.is_none() {
                return Err(Failure::invalid(
                    "Removal requires the current entry revision",
                ));
            }
            if let Err(error) = session.remove_entry(domain, id).await {
                return Ok(WriteResult::uncertain(write.item.clone(), error.into()));
            }
            return Ok(match session.media(domain, id).await {
                Ok(Some(media)) if media.my_list_status.is_none() => {
                    confirm(write, mapping::item(domain, &media, None))
                }
                _ => WriteResult::uncertain(write.item.clone(), Error::InvalidResponse.into()),
            });
        }
        if state.tracked && write.operation() == Operation::Create {
            return Ok(WriteResult::conflicted(before));
        }
        if !state.tracked && write.operation() != Operation::Create {
            return Err(Failure::invalid("Entry creation was not requested"));
        }
        let params = parameters(domain, &media, state, &write.fields)?;
        if params.is_empty() {
            return Ok(WriteResult::unchanged(before));
        }
        match session.save(domain, id, &params).await? {
            Save::CredentialsRenewed if retry_revision.is_none() => {
                retry_revision = Some(state.revision.clone().ok_or(Error::InvalidResponse)?);
            }
            Save::CredentialsRenewed => return Err(Error::Unauthorized.into()),
            Save::Uncertain(error) => {
                return Ok(WriteResult::uncertain(write.item.clone(), error.into()));
            }
            Save::Saved(saved) => {
                let after = mapping::item(domain, &media, Some(&saved));
                return Ok(confirm(write, after));
            }
        }
    }
}

fn confirm(write: &Write, after: Result<Item>) -> WriteResult {
    let item = match after {
        Ok(item) => item,
        Err(failure) => return WriteResult::uncertain(write.item.clone(), failure),
    };
    if item
        .state
        .as_ref()
        .is_some_and(|state| write.fields.iter().all(|value| matches_field(state, value)))
    {
        WriteResult::applied(item)
    } else {
        WriteResult::uncertain(
            write.item.clone(),
            Failure::coded(
                FailureKind::InvalidData,
                "unconfirmed_write",
                "MyAnimeList did not confirm the requested changes",
            ),
        )
    }
}

fn normalize_ratings(fields: &mut [FieldValue]) -> Result<()> {
    for field in fields {
        if let Some(value::Kind::Rating(score)) = field.value.as_mut().and_then(|v| v.kind.as_mut())
        {
            *score = canonical_rating(score)
                .filter(|n| n.parse::<u8>().is_ok_and(|n| (1..=10).contains(&n)))
                .ok_or_else(|| {
                    Failure::invalid("MyAnimeList ratings must be integers from 1 through 10")
                })?;
        }
    }
    Ok(())
}

fn matches_field(state: &State, field: &FieldValue) -> bool {
    state.fields.iter().any(|old| old.confirms(field))
}

fn parameters(
    domain: Domain,
    media: &Media,
    state: &State,
    fields: &[FieldValue],
) -> Result<Vec<(&'static str, String)>> {
    use field::Kind as Field;
    use value::Kind as Value;
    let entry = media.my_list_status.as_ref();
    let mut params = Vec::new();
    let mut active = false;
    let mut status = None;
    let mut completions = None;
    for field in fields {
        let kind = field.field.as_ref().and_then(|field| field.kind.as_ref());
        let value = field.value.as_ref().and_then(|value| value.kind.as_ref());
        match (kind, value) {
            (Some(Field::Membership(list)), Some(Value::Flag(true))) if list == "tracked" => {}
            (Some(Field::Membership(_)), _) => return Err(Failure::unsupported()),
            _ if matches_field(state, field) => continue,
            (Some(Field::Progress(axis)), Some(Value::Count(count))) => {
                let axis = domain
                    .axes()
                    .iter()
                    .find(|candidate| candidate.name() == axis)
                    .ok_or_else(Failure::unsupported)?;
                if *count > i32::MAX as u32 || axis.total(media).is_some_and(|total| *count > total)
                {
                    return Err(Failure::invalid("Progress exceeds the MyAnimeList extent"));
                }
                active |= *count > 0;
                params.push((axis.parameter(), count.to_string()));
            }
            (Some(Field::Rating(())), Some(Value::Rating(score))) => {
                params.push(("score", score.clone()))
            }
            (Some(Field::Rating(())), None) => params.push(("score", "0".into())),
            (Some(Field::Status(())), Some(Value::Status(value))) => {
                status = Some(Status::try_from(*value).map_err(|_| Failure::unsupported())?);
            }
            (Some(Field::Completions(())), Some(Value::Count(total))) => completions = Some(*total),
            _ => return Err(Failure::unsupported()),
        }
    }
    if let Some(total) = completions {
        let repeats = total
            .checked_sub(1)
            .filter(|&n| n <= i32::MAX as u32)
            .ok_or_else(|| Failure::invalid("Invalid MyAnimeList completion count"))?;
        if !matches!(status, Some(Status::Completed | Status::Repeating))
            && entry.and_then(|e| e.completions()).is_none()
        {
            return Err(Failure::invalid("First completion is unconfirmed"));
        }
        params.push((domain.repeat_count(), repeats.to_string()));
    }
    if entry.is_none() && status.is_none() {
        status = Some(if active {
            Status::Active
        } else {
            Status::Planning
        });
    }
    if let Some(status) = status {
        params.push(("status", mapping::native_status(domain, status)?.into()));
        let repeating = status == Status::Repeating;
        if repeating || entry.is_some_and(|e| e.repeating == Some(true)) {
            params.push((domain.repeat_flag(), repeating.to_string()));
        }
    }
    Ok(params)
}
