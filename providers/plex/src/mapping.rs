use std::collections::{BTreeMap, BTreeSet};

use sha2::{Digest, Sha256};
use trakkin_provider_sdk::{
    NativeRef,
    common::ScalarValue,
    control::model::{Key, Term},
    library::{
        self, ContentAddress, MetadataField, Observation, content_address::Location, field, value,
    },
};

use crate::{capabilities::Capabilities, model::MediaItem};

pub const KEY_NAMESPACE: &str = "plex";
pub const MEDIA_NAMESPACE: &str = "dev.trakkin.media";

pub const LOCAL_NAMESPACE: &str = "dev.trakkin.plex";
pub const PLEX_REFERENCE_NAMESPACE: &str = "tv.plex";
pub const IMDB_REFERENCE_NAMESPACE: &str = "com.imdb";
pub const TMDB_REFERENCE_NAMESPACE: &str = "org.themoviedb";
pub const TVDB_REFERENCE_NAMESPACE: &str = "com.thetvdb";
pub const MUSICBRAINZ_REFERENCE_NAMESPACE: &str = "org.musicbrainz";
pub const ANIDB_REFERENCE_NAMESPACE: &str = "net.anidb";

pub const THUMB: &str = "thumb";
pub const ART: &str = "art";
pub const COMPOSITE: &str = "composite";

const HAMA_AGENT: &str = "com.plexapp.agents.hama";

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

pub(crate) fn item(
    item: &MediaItem,
    server: &str,
    ordered: Option<ContentAddress>,
) -> library::Item {
    let mut fields = BTreeMap::new();
    let mut push = |key: &str, label: &str, value: Option<String>| {
        if let Some(value) = value.and_then(display_text) {
            fields.insert(key.into(), metadata(label, [ScalarValue::Text(value)]));
        }
    };
    push("type", "Type", Some(item.media_type.clone()));
    push("description", "Description", item.summary.clone());
    push(
        "runtime",
        "Runtime",
        item.duration
            .filter(|value| *value >= 0)
            .map(|value| format!("{} min {} sec", value / 60_000, (value / 1000) % 60)),
    );
    push(
        "release_date",
        "Release date",
        item.originally_available_at.clone(),
    );
    let (index_label, parent_index_label) = match item.media_type.as_str() {
        "episode" => ("Episode", "Season"),
        "track" => ("Track", "Disc"),
        "season" => ("Season", "Parent index"),
        _ => ("Index", "Parent index"),
    };
    for (key, label, value) in [
        ("year", "Year", item.year),
        ("index", index_label, item.index),
        ("parent_index", parent_index_label, item.parent_index),
    ] {
        if let Some(value) = value {
            fields.insert(key.into(), metadata(label, [ScalarValue::Integer(value)]));
        }
    }
    let genres = item
        .genres
        .iter()
        .filter_map(|genre| display_text(genre.tag.clone()))
        .collect::<Vec<_>>();
    if !genres.is_empty() {
        fields.insert(
            "genres".into(),
            metadata("Genres", genres.into_iter().map(ScalarValue::Text)),
        );
    }

    let addresses = addresses(item, server);
    let alternates = alternates(item, ordered);
    let capabilities = Capabilities::for_item(&item.media_type);
    let state = state(item, addresses.iter().chain(&alternates), capabilities);
    library::Item {
        key: item.rating_key.clone(),
        parent: item.parent_rating_key.clone(),
        capability_profile: capabilities.id().into(),
        title: display_name(item),
        order: order(item),
        metadata: fields,
        addresses,
        alternates,
        artwork: Some(artwork(item)),
        extents: Vec::new(),
        state: Some(state),
    }
}

fn artwork(item: &MediaItem) -> library::Artwork {
    let key = |path: &Option<String>, key: &str| non_empty(path.as_deref()).map(|_| key.to_owned());
    let thumb = key(&item.thumb, THUMB);
    let art = key(&item.art, ART);
    match item.media_type.as_str() {
        "movie" | "show" | "season" => library::Artwork {
            portrait: thumb,
            landscape: art,
            ..Default::default()
        },
        "artist" | "album" | "track" => library::Artwork {
            landscape: art,
            square: thumb,
            ..Default::default()
        },
        // An episode's thumb is a still and its art belongs to the show.
        _ => library::Artwork {
            landscape: thumb,
            ..Default::default()
        },
    }
}

fn metadata(label: &str, values: impl IntoIterator<Item = ScalarValue>) -> MetadataField {
    MetadataField {
        label: label.into(),
        values: values.into_iter().map(Into::into).collect(),
    }
}

fn state<'a>(
    item: &MediaItem,
    addresses: impl Iterator<Item = &'a ContentAddress>,
    capabilities: Capabilities,
) -> library::State {
    let mut fields = vec![Observation::membership("library", true)];
    if capabilities.tracks_plays()
        && let Some(count) = item.view_count.and_then(|count| u32::try_from(count).ok())
    {
        fields.push(Observation::new(
            field::Kind::Completed(()),
            value::Kind::Flag(count > 0),
        ));
        fields.push(Observation::new(
            field::Kind::Completions(()),
            value::Kind::Count(count),
        ));
    }
    match item.user_rating {
        Some(0.0) => fields.push(Observation::empty(field::Kind::Rating(()))),
        Some(rating) if rating > 0.0 && rating <= 10.0 => fields.push(Observation::new(
            field::Kind::Rating(()),
            value::Kind::Rating(rating.to_string()),
        )),
        _ => {}
    }
    library::State {
        tracked: true,
        fields,
        revision: Some(provider_revision(item, addresses)),
    }
}

fn addresses(item: &MediaItem, server: &str) -> Vec<ContentAddress> {
    let mut addresses = vec![ContentAddress::reference(reference(
        server,
        &item.rating_key,
    ))];
    if let ("episode", Some(parent), Some(index)) = (
        item.media_type.as_str(),
        &item.parent_rating_key,
        item.index,
    ) && index >= 0
    {
        let parent =
            serde_json::to_string(&reference(server, parent)).expect("a reference is serializable");
        addresses.push(ContentAddress::selection(format!(
            "{parent} :: episode(episode={index})"
        )));
    }
    addresses
}

fn alternates(item: &MediaItem, ordered: Option<ContentAddress>) -> Vec<ContentAddress> {
    let primary = item
        .guid
        .as_deref()
        .and_then(|guid| mapping_unit(guid, &item.media_type));
    let mut references = alternate_ids(item)
        .chain(primary.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    references.sort_by_key(|reference| {
        let namespace = reference.split_once("://").map_or("", |(ns, _)| ns);
        (
            namespace == PLEX_REFERENCE_NAMESPACE,
            primary.as_ref() != Some(reference),
            precedence(namespace, &item.media_type),
        )
    });
    let mut alternates = ordered
        .into_iter()
        .chain(hama_episode(item))
        .collect::<Vec<_>>();
    for address in references.into_iter().map(ContentAddress::reference) {
        if !alternates.contains(&address) {
            alternates.push(address);
        }
    }
    alternates
}

fn precedence(namespace: &str, media_type: &str) -> usize {
    let order: &[&str] = match media_type {
        "movie" => &[
            TMDB_REFERENCE_NAMESPACE,
            IMDB_REFERENCE_NAMESPACE,
            TVDB_REFERENCE_NAMESPACE,
        ],
        "artist" | "album" | "track" => &[MUSICBRAINZ_REFERENCE_NAMESPACE],
        _ => &[
            TMDB_REFERENCE_NAMESPACE,
            TVDB_REFERENCE_NAMESPACE,
            IMDB_REFERENCE_NAMESPACE,
        ],
    };
    order
        .iter()
        .position(|candidate| *candidate == namespace)
        .unwrap_or(order.len())
}

pub(crate) fn alternate_ids(item: &MediaItem) -> impl Iterator<Item = String> + '_ {
    item.guids
        .iter()
        .filter_map(|guid| mapping_unit(&guid.id, &item.media_type))
}

pub fn reference(server: &str, native: &str) -> String {
    format!("{LOCAL_NAMESPACE}://server/{server}/item/{native}")
}

pub fn order(item: &MediaItem) -> Vec<i64> {
    item.index.filter(|index| *index >= 0).into_iter().collect()
}

pub fn mapping_unit(guid: &str, media_type: &str) -> Option<String> {
    let (scheme, identifier) = guid.split_once("://")?;
    if identifier.is_empty() {
        return None;
    }
    let scheme = scheme.to_ascii_lowercase();
    let (namespace, value) = match scheme.as_str() {
        // Only the connected server and rating key can establish a local address.
        LOCAL_NAMESPACE => return None,
        "plex" | PLEX_REFERENCE_NAMESPACE => {
            let (kind, key) = identifier.split_once('/')?;
            if kind != media_type || key.is_empty() || key.contains('/') {
                return None;
            }
            (PLEX_REFERENCE_NAMESPACE.to_owned(), identifier.to_owned())
        }
        "imdb" => (
            IMDB_REFERENCE_NAMESPACE.to_owned(),
            format!("{}/{}", imdb_resource(identifier)?, identifier),
        ),
        "tmdb" => (
            TMDB_REFERENCE_NAMESPACE.to_owned(),
            format!(
                "{}/{}",
                video_resource(media_type, "tv")?,
                numeric_identifier(identifier)?
            ),
        ),
        "tvdb" => (
            TVDB_REFERENCE_NAMESPACE.to_owned(),
            format!(
                "{}/{}",
                video_resource(media_type, "series")?,
                numeric_identifier(identifier)?
            ),
        ),
        "mbid" => (
            MUSICBRAINZ_REFERENCE_NAMESPACE.to_owned(),
            format!("{}/{}", musicbrainz_resource(media_type)?, identifier),
        ),
        "com.plexapp.agents.themoviedb" if matches!(media_type, "show" | "movie") => (
            TMDB_REFERENCE_NAMESPACE.to_owned(),
            format!(
                "{}/{}",
                video_resource(media_type, "tv")?,
                legacy_id(identifier)?
            ),
        ),
        "com.plexapp.agents.thetvdb" if media_type == "show" => (
            TVDB_REFERENCE_NAMESPACE.to_owned(),
            format!("series/{}", legacy_id(identifier)?),
        ),
        HAMA_AGENT => hama(identifier, media_type)?,
        _ if reverse_dns_guid_scheme(&scheme) => {
            match scheme.as_str() {
                TMDB_REFERENCE_NAMESPACE | TVDB_REFERENCE_NAMESPACE => {
                    let (resource, id) = identifier.split_once('/')?;
                    let hierarchy = if scheme == TMDB_REFERENCE_NAMESPACE {
                        "tv"
                    } else {
                        "series"
                    };
                    if video_resource(media_type, hierarchy)? != resource
                        || numeric_identifier(id).is_none()
                    {
                        return None;
                    }
                }
                MUSICBRAINZ_REFERENCE_NAMESPACE => {
                    let (resource, id) = identifier.split_once('/')?;
                    if musicbrainz_resource(media_type)? != resource || id.is_empty() {
                        return None;
                    }
                }
                IMDB_REFERENCE_NAMESPACE => {
                    let (resource, id) = identifier.split_once('/')?;
                    if imdb_resource(id)? != resource {
                        return None;
                    }
                }
                _ => {}
            }
            (scheme, identifier.to_owned())
        }
        _ => return None,
    };
    let reference = format!("{namespace}://{value}");
    NativeRef::is_valid(&reference).then_some(reference)
}

fn hama(identifier: &str, media_type: &str) -> Option<(String, String)> {
    let identifier = identifier.split_once('?').map_or(identifier, |(id, _)| id);
    let (source, id) = identifier.split_once('-')?;
    match source {
        "anidb" if matches!(media_type, "show" | "movie") => Some((
            ANIDB_REFERENCE_NAMESPACE.to_owned(),
            format!("anime/{}", numeric_identifier(id)?),
        )),
        "tvdb" | "tvdb2" | "tvdb3" | "tvdb4" | "tvdb5" if media_type == "show" => Some((
            TVDB_REFERENCE_NAMESPACE.to_owned(),
            format!("series/{}", numeric_identifier(id)?),
        )),
        "tmdb" => Some((
            TMDB_REFERENCE_NAMESPACE.to_owned(),
            format!(
                "{}/{}",
                video_resource(media_type, "tv")?,
                numeric_identifier(id)?
            ),
        )),
        "imdb" => Some((
            IMDB_REFERENCE_NAMESPACE.to_owned(),
            format!("{}/{}", imdb_resource(id)?, id),
        )),
        _ => None,
    }
}

fn hama_episode(item: &MediaItem) -> Option<ContentAddress> {
    if item.media_type != "episode" {
        return None;
    }
    let path = item
        .guid
        .as_deref()?
        .strip_prefix(HAMA_AGENT)?
        .strip_prefix("://anidb-")?;
    let mut parts = path
        .split_once('?')
        .map_or(path, |(path, _)| path)
        .split('/');
    let anime = numeric_identifier(parts.next()?)?;
    let target = match number(parts.next()?)? {
        1 => "episode",
        0 => "special",
        _ => return None,
    };
    let episode = numeric_identifier(parts.next()?)?;
    parts.next().is_none().then(|| {
        ContentAddress::selection(format!(
            "{ANIDB_REFERENCE_NAMESPACE}://anime/{anime} :: {target}({target}={episode})"
        ))
    })
}

fn legacy_id(identifier: &str) -> Option<u64> {
    numeric_identifier(identifier.split_once('?').map_or(identifier, |(id, _)| id))
}

pub(crate) fn number(text: &str) -> Option<u64> {
    let value: u64 = text.parse().ok()?;
    (value.to_string() == text).then_some(value)
}

pub(crate) fn numeric_identifier(text: &str) -> Option<u64> {
    number(text).filter(|id| *id > 0)
}

fn imdb_resource(identifier: &str) -> Option<&'static str> {
    let digits = identifier.get(2..)?;
    if !(7..=24).contains(&digits.len()) || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    match identifier.get(..2)? {
        "tt" => Some("title"),
        "nm" => Some("name"),
        "co" => Some("company"),
        _ => None,
    }
}

fn video_resource<'a>(media_type: &'a str, series: &'a str) -> Option<&'a str> {
    match media_type {
        "show" => Some(series),
        "movie" | "season" | "episode" | "person" => Some(media_type),
        _ => None,
    }
}

fn reverse_dns_guid_scheme(scheme: &str) -> bool {
    scheme.contains('.')
        && scheme.split('.').all(|label| {
            !label.is_empty()
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        })
}

fn musicbrainz_resource(media_type: &str) -> Option<&'static str> {
    match media_type {
        "artist" => Some("artist"),
        "album" => Some("release-group"),
        "track" => Some("recording"),
        _ => None,
    }
}

fn provider_revision<'a>(
    item: &MediaItem,
    addresses: impl Iterator<Item = &'a ContentAddress>,
) -> String {
    let mut hash = Sha256::new();
    for value in [
        item.updated_at,
        item.last_viewed_at,
        item.view_count,
        item.view_offset,
    ] {
        hash.update([u8::from(value.is_some())]);
        if let Some(value) = value {
            hash.update(value.to_le_bytes());
        }
    }
    if let Some(rating) = item.user_rating {
        hash.update([0]);
        hash.update(rating.to_bits().to_le_bytes());
    }
    for address in addresses {
        let (tag, text) = match &address.location {
            Some(Location::Reference(text)) => (1, text),
            Some(Location::Selection(text)) => (2, text),
            _ => continue,
        };
        hash.update([tag]);
        hash.update(text.len().to_le_bytes());
        hash.update(text.as_bytes());
    }
    hex::encode(hash.finalize())
}

fn display_name(item: &MediaItem) -> String {
    let rating_key = display_part(&item.rating_key).unwrap_or_else(|| "unknown".to_owned());
    let title =
        display_part(&item.title).unwrap_or_else(|| format!("Untitled Plex item {rating_key}"));
    let mut parts = Vec::with_capacity(3);
    if let Some(grandparent) = item.grandparent_title.as_deref().and_then(display_part) {
        parts.push(grandparent);
    }
    if let Some(parent) = item.parent_title.as_deref().and_then(display_part) {
        parts.push(parent);
    }
    parts.push(title);
    parts.join(" - ")
}

fn display_part(value: &str) -> Option<String> {
    let normalized = value
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect::<String>();
    let normalized = normalized.trim();
    (!normalized.is_empty()).then(|| normalized.to_owned())
}

fn display_text(value: String) -> Option<String> {
    let value = value
        .chars()
        .filter(|character| !character.is_control() || matches!(character, '\n' | '\r' | '\t'))
        .collect::<String>();
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

fn non_empty(value: Option<&str>) -> Option<&str> {
    value.filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn media(media_type: &str, guid: &str, ids: &[&str]) -> MediaItem {
        serde_json::from_value(serde_json::json!({
            "ratingKey": "1", "type": media_type, "title": "Title", "guid": guid,
            "Guid": ids.iter().map(|id| serde_json::json!({"id": id})).collect::<Vec<_>>()
        }))
        .unwrap()
    }

    fn locations(item: &MediaItem) -> Vec<String> {
        alternates(item, None)
            .into_iter()
            .filter_map(|address| match address.location? {
                Location::Reference(text) | Location::Selection(text) => Some(text),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn only_the_server_supplies_addresses() {
        let native = media(
            "movie",
            "dev.trakkin.plex://server/other/item/2",
            &["tmdb://12", "tmdb://12"],
        );
        assert_eq!(
            addresses(&native, "home"),
            [ContentAddress::reference(reference("home", "1"))]
        );
        assert_eq!(locations(&native), ["org.themoviedb://movie/12"]);
    }

    #[test]
    fn the_primary_agent_ranks_first_and_plex_last() {
        let ids = [
            "tvdb://7",
            "imdb://tt0012345",
            "tmdb://12",
            "com.example.agent://movie/9",
        ];
        assert_eq!(
            locations(&media("movie", "plex://movie/abc", &ids)),
            [
                "org.themoviedb://movie/12",
                "com.imdb://title/tt0012345",
                "com.thetvdb://movie/7",
                "com.example.agent://movie/9",
                "tv.plex://movie/abc",
            ]
        );
        assert_eq!(
            locations(&media(
                "movie",
                "com.plexapp.agents.hama://anidb-5?lang=en",
                &ids
            ))[0],
            "net.anidb://anime/5"
        );
    }

    #[test]
    fn hama_episodes_select_anidb_episodes_and_specials() {
        let episode = |guid: &str| locations(&media("episode", guid, &[]));
        assert_eq!(
            episode("com.plexapp.agents.hama://anidb-5/1/4?lang=en"),
            ["net.anidb://anime/5 :: episode(episode=4)"]
        );
        assert_eq!(
            episode("com.plexapp.agents.hama://anidb-5/0/2"),
            ["net.anidb://anime/5 :: special(special=2)"]
        );
        assert!(episode("com.plexapp.agents.hama://anidb-5/2/1").is_empty());
    }

    #[test]
    fn artwork_follows_the_shape_plex_uses_for_each_type() {
        let shapes = |media_type: &str| {
            let mut native = media(media_type, "plex://movie/abc", &[]);
            native.thumb = Some("/library/metadata/1/thumb/2".into());
            native.art = Some("/library/metadata/1/art/2".into());
            let artwork = item(&native, "home", None).artwork.unwrap();
            (artwork.portrait, artwork.landscape, artwork.square)
        };
        let key = |value: &str| Some(value.to_owned());
        for media_type in ["movie", "show", "season"] {
            assert_eq!(shapes(media_type), (key(THUMB), key(ART), None));
        }
        assert_eq!(shapes("episode"), (None, key(THUMB), None));
        for media_type in ["artist", "album", "track"] {
            assert_eq!(shapes(media_type), (None, key(ART), key(THUMB)));
        }
        assert_eq!(
            item(&media("movie", "plex://movie/abc", &[]), "home", None).artwork,
            Some(library::Artwork::default())
        );
    }

    #[test]
    fn losing_a_confirmed_zero_play_count_changes_the_write_revision() {
        let mut native = media("movie", "plex://movie/abc", &[]);
        let revision = |native: &MediaItem| item(native, "home", None).state.unwrap().revision;
        native.view_count = Some(0);
        let unwatched = revision(&native);
        native.view_count = None;
        assert_ne!(unwatched, revision(&native));
    }
}
