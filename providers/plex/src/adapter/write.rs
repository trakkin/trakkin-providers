use reqwest::Method;
use trakkin_provider_sdk::library::*;

use super::{PlexConnection, errors::native_failure, library::get};
use crate::{capabilities::Capabilities, model::LibrarySection};

const LIBRARY: &str = "com.plexapp.plugins.library";

pub(super) async fn write(
    connection: &PlexConnection,
    section: &LibrarySection,
    write: Write,
) -> WriteResult {
    let key = write.item.clone();
    match execute(connection, section, write).await {
        Ok(result) => result,
        Err(error) => WriteResult::rejected(key, error),
    }
}

async fn execute(
    connection: &PlexConnection,
    section: &LibrarySection,
    write: Write,
) -> Result<WriteResult> {
    if write.operation() != Operation::Update {
        return Err(Failure::unsupported());
    }
    let current = get(connection, section, &write.item)
        .await?
        .ok_or_else(|| Failure::invalid("Plex item no longer exists"))?;
    let state = current.state.as_ref().expect("Plex items carry state");
    if let Some(revision) = &write.expected_revision
        && Some(revision) != state.revision.as_ref()
    {
        return Ok(WriteResult::conflicted(current));
    }
    let capabilities = Capabilities::for_section(&section.media_type)
        .find(|caps| caps.id() == current.capability_profile)
        .ok_or_else(Failure::unsupported)?;
    let mut requests = Vec::new();
    for field in &write.fields {
        if state.fields.iter().any(|old| old.confirms(field)) {
            continue;
        }
        requests.push(request(capabilities, field)?);
    }
    if requests.is_empty() {
        return Ok(WriteResult::unchanged(current));
    }
    let query = [("key", write.item.as_str()), ("identifier", LIBRARY)];
    for path in requests {
        if let Err(error) = connection
            .client
            .send_with_query(Method::GET, path, &query)
            .await
        {
            return Ok(WriteResult::uncertain(write.item, native_failure(error)));
        }
    }
    Ok(match get(connection, section, &write.item).await {
        Ok(Some(item)) => WriteResult::applied(item),
        Ok(None) => WriteResult::uncertain(
            write.item,
            Failure::new(
                FailureKind::Unavailable,
                "Plex item disappeared after the write",
            ),
        ),
        Err(error) => WriteResult::uncertain(write.item, error),
    })
}

fn request(capabilities: Capabilities, field: &FieldValue) -> Result<&'static str> {
    let kind = field.field.as_ref().and_then(|field| field.kind.as_ref());
    let value = field.value.as_ref().and_then(|value| value.kind.as_ref());
    match (kind, value) {
        (Some(field::Kind::Completed(())), Some(value::Kind::Flag(watched)))
            if capabilities.tracks_plays() =>
        {
            Ok(if *watched {
                "/:/scrobble"
            } else {
                "/:/unscrobble"
            })
        }
        _ => Err(Failure::unsupported()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn music_writes_follow_the_advertised_profile() {
        let profiles: Vec<_> = Capabilities::for_section("artist")
            .map(Capabilities::profile)
            .collect();
        assert_eq!(profiles.len(), 2);
        let completed = FieldValue::new(field::Kind::Completed(()), value::Kind::Flag(true));
        for media_type in ["artist", "album", "track"] {
            let capabilities = Capabilities::for_item(media_type);
            let profile = profiles
                .iter()
                .find(|profile| profile.id == capabilities.id())
                .unwrap();
            let writable = profile
                .fields
                .iter()
                .any(|field| field.writable && field.field == completed.field);
            assert_eq!(writable, media_type == "track");
            assert_eq!(request(capabilities, &completed).is_ok(), writable);
        }
    }
}
