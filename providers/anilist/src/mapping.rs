use std::collections::BTreeMap;

use trakkin_provider_sdk::library::{ContentAddress, Extent, FieldValue, Item, Key, State};

use crate::client::Entry;

pub const KEY_NAMESPACE: &str = "anilist";
pub const ANILIST: &str = "co.anilist";

pub(crate) const PROGRESS_AXIS: &str = "episode";

pub fn reference(id: u32) -> String {
    format!("{ANILIST}://media/{id}")
}

pub fn key(value: impl Into<String>) -> Key {
    Key::new(KEY_NAMESPACE, value)
}

// An entry appears once for its status and again in every custom list it belongs to.
pub(crate) fn items(entries: &[Entry]) -> Vec<Item> {
    let entries: BTreeMap<_, _> = entries
        .iter()
        .map(|entry| (entry.media.id, entry))
        .collect();
    entries.into_values().map(item).collect()
}

pub(crate) fn item(entry: &Entry) -> Item {
    let media = &entry.media;
    let reference = reference(media.id);
    let completed = matches!(entry.status.as_deref(), Some("COMPLETED" | "REPEATING"));
    let extent = media.episodes.map(|count| Extent {
        axis: PROGRESS_AXIS.into(),
        count,
    });
    Item {
        key: media.id.to_string(),
        title: media.title.user_preferred.clone(),
        addresses: vec![
            ContentAddress::reference(&reference),
            ContentAddress::counter(&reference, PROGRESS_AXIS),
        ],
        extents: extent.into_iter().collect(),
        state: Some(State {
            fields: vec![
                FieldValue::completed(completed),
                FieldValue::progress(PROGRESS_AXIS, entry.progress),
            ],
            revision: entry.revision(),
        }),
        ..Default::default()
    }
}
