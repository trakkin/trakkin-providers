use trakkin_provider_sdk::{
    control::model::{Key, Term},
    library::{self, ContentAddress, FieldValue},
};

use crate::model::MediaItem;

pub const KEY_NAMESPACE: &str = "plex";
pub const MEDIA_NAMESPACE: &str = "dev.trakkin.media";

pub const IMDB_REFERENCE_NAMESPACE: &str = "com.imdb";
pub const TMDB_REFERENCE_NAMESPACE: &str = "org.themoviedb";
pub const TVDB_REFERENCE_NAMESPACE: &str = "com.thetvdb";

pub fn key(value: impl Into<String>) -> Key {
    Key {
        namespace: KEY_NAMESPACE.to_owned(),
        value: value.into(),
    }
}

pub fn account_key(machine_identifier: &str) -> Key {
    key(format!("account:{machine_identifier}"))
}

pub fn source_key(section_key: &str) -> Key {
    key(format!("library:{section_key}"))
}

pub fn parse_source_key(value: &Key) -> Option<&str> {
    if value.namespace != KEY_NAMESPACE {
        return None;
    }
    value.value.strip_prefix("library:")
}

pub fn term(namespace: &str, name: impl Into<String>) -> Term {
    Term {
        namespace: namespace.to_owned(),
        name: name.into(),
    }
}

pub(crate) fn item(item: &MediaItem, show: Option<&MediaItem>) -> library::Item {
    let watchable = matches!(item.media_type.as_str(), "movie" | "episode");
    library::Item {
        key: item.rating_key.clone(),
        parent: item.parent_rating_key.clone(),
        title: item.title.clone(),
        order: item.index.into_iter().collect(),
        addresses: addresses(item, show),
        state: watchable.then(|| library::State {
            fields: vec![FieldValue::completed(
                item.view_count.is_some_and(|count| count > 0),
            )],
            revision: None,
        }),
        ..Default::default()
    }
}

fn addresses(item: &MediaItem, show: Option<&MediaItem>) -> Vec<ContentAddress> {
    match (item.media_type.as_str(), item.parent_index, item.index) {
        ("episode", Some(season), Some(episode)) => show
            .into_iter()
            .flat_map(references)
            .map(|show| format!("{show} :: episode(season={season}, episode={episode})"))
            .map(ContentAddress::selection)
            .collect(),
        _ => references(item).map(ContentAddress::reference).collect(),
    }
}

// TMDB and TVDB number films and shows separately.
fn references(item: &MediaItem) -> impl Iterator<Item = String> + '_ {
    let resources = match item.media_type.as_str() {
        "movie" => Some(("movie", "movie")),
        "show" => Some(("tv", "series")),
        _ => None,
    };
    item.guids.iter().filter_map(move |guid| {
        let (tmdb, tvdb) = resources?;
        match guid.id.split_once("://")? {
            ("imdb", id) => Some(format!("{IMDB_REFERENCE_NAMESPACE}://title/{id}")),
            ("tmdb", id) => Some(format!("{TMDB_REFERENCE_NAMESPACE}://{tmdb}/{id}")),
            ("tvdb", id) => Some(format!("{TVDB_REFERENCE_NAMESPACE}://{tvdb}/{id}")),
            _ => None,
        }
    })
}
