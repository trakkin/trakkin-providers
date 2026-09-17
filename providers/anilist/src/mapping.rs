use trakkin_provider_sdk::library::{self, Extent, FieldValue, Key};

use crate::model::{ListEntry, Media as NativeMedia};

pub const KEY_NAMESPACE: &str = "anilist";
pub const ANILIST: &str = "co.anilist";

pub(crate) const MEDIA_TYPE: &str = "ANIME";
pub(crate) const PROGRESS_AXIS: &str = "episode";

pub fn reference(id: u32) -> String {
    format!("{ANILIST}://media/{id}")
}

pub fn key(value: impl Into<String>) -> Key {
    Key::new(KEY_NAMESPACE, value)
}

pub(crate) fn item(native: &NativeMedia, entry: Option<&ListEntry>) -> library::Item {
    let reference = reference(native.id);
    let title = native
        .title
        .as_ref()
        .and_then(|title| {
            title
                .user_preferred
                .as_ref()
                .or(title.english.as_ref())
                .or(title.romaji.as_ref())
        })
        .filter(|title| !title.trim().is_empty())
        .cloned()
        .unwrap_or_else(|| format!("AniList {}", native.id));
    let extents = native
        .episodes
        .map(|count| Extent {
            axis: PROGRESS_AXIS.into(),
            count,
        })
        .into_iter()
        .collect();
    let addresses = vec![
        library::ContentAddress::reference(&reference),
        library::ContentAddress::counter(&reference, PROGRESS_AXIS),
    ];
    library::Item {
        key: native.id.to_string(),
        title,
        addresses,
        extents,
        state: Some(state(entry)),
        ..Default::default()
    }
}

fn state(entry: Option<&ListEntry>) -> library::State {
    let status = entry.and_then(|entry| entry.status.as_deref());
    let progress = entry.and_then(|entry| entry.progress).unwrap_or_default();
    library::State {
        fields: vec![
            FieldValue::completed(matches!(status, Some("COMPLETED" | "REPEATING"))),
            FieldValue::progress(PROGRESS_AXIS, progress),
        ],
        revision: entry
            .and_then(|entry| entry.updated_at)
            .map(|updated_at| updated_at.to_string()),
    }
}
