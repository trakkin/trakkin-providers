use reqwest::Method;
use trakkin_provider_sdk::library::*;

use super::{PlexConnection, errors::native_failure, library::get};
use crate::model::LibrarySection;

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
    let current = get(connection, section, &write.item)
        .await?
        .ok_or_else(|| Failure::invalid("Plex item no longer exists"))?;
    let state = current.state.as_ref().ok_or_else(Failure::unsupported)?;
    let mut requests = Vec::new();
    for field in &write.fields {
        if state.fields.contains(field) {
            continue;
        }
        requests.push(request(field)?);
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

fn request(field: &FieldValue) -> Result<&'static str> {
    let kind = field.field.as_ref().and_then(|field| field.kind.as_ref());
    let value = field.value.as_ref().and_then(|value| value.kind.as_ref());
    match (kind, value) {
        (Some(field::Kind::Completed(())), Some(value::Kind::Flag(watched))) => Ok(if *watched {
            "/:/scrobble"
        } else {
            "/:/unscrobble"
        }),
        _ => Err(Failure::unsupported()),
    }
}
