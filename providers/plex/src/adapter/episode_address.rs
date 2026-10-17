use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;
use serde_json::Value;
use trakkin_provider_sdk::library::ContentAddress;

use super::{PlexConnection, library::valid_key};
use crate::{
    mapping::{self, TMDB_REFERENCE_NAMESPACE, TVDB_REFERENCE_NAMESPACE, numeric_identifier},
    model::{LibrarySection, MediaItem},
};

const SERIES_AGENT: &str = "tv.plex.agents.series";

#[derive(Clone, Copy)]
enum Order {
    TmdbAired,
    TvdbAired,
    TvdbDvd,
    TvdbAbsolute,
}

struct Coordinates {
    season: u64,
    episode: u64,
}

struct BoundShow {
    guid: String,
    id: u64,
    order: Order,
}

#[derive(Default)]
pub(super) struct SeriesAddresses {
    section: String,
    shows: BTreeMap<String, BoundShow>,
}

#[derive(Deserialize)]
struct ShowPage {
    #[serde(rename = "Metadata", default)]
    metadata: Vec<Show>,
}

#[derive(Deserialize)]
struct Show {
    #[serde(flatten)]
    native: MediaItem,
    #[serde(flatten)]
    agent_fields: BTreeMap<String, Value>,
}

#[derive(Eq, PartialEq)]
enum Preference<'a> {
    Inherit,
    Explicit(&'a str),
}

impl Order {
    fn basis(self) -> (&'static str, &'static str, Option<&'static str>) {
        match self {
            Self::TmdbAired => (TMDB_REFERENCE_NAMESPACE, "tv", None),
            Self::TvdbAired => (TVDB_REFERENCE_NAMESPACE, "series", Some("official")),
            Self::TvdbDvd => (TVDB_REFERENCE_NAMESPACE, "series", Some("dvd")),
            Self::TvdbAbsolute => (TVDB_REFERENCE_NAMESPACE, "series", Some("absolute")),
        }
    }

    fn series_ids(self, item: &MediaItem) -> impl Iterator<Item = u64> + '_ {
        let (namespace, kind, _) = self.basis();
        let prefix = format!("{namespace}://{kind}/");
        mapping::alternate_ids(item)
            .filter_map(move |reference| numeric_identifier(reference.strip_prefix(&prefix)?))
    }

    fn reference(self, show: u64) -> String {
        let (namespace, kind, _) = self.basis();
        format!("{namespace}://{kind}/{show}")
    }

    fn selection(self, show: u64, coordinates: Coordinates) -> String {
        let (_, _, order) = self.basis();
        let order = order
            .map(|name| format!("order={name}, "))
            .unwrap_or_default();
        format!(
            "{} :: episode({order}season={}, episode={})",
            self.reference(show),
            coordinates.season,
            coordinates.episode
        )
    }
}

impl SeriesAddresses {
    pub(super) async fn read<'a>(
        connection: &PlexConnection,
        section: &LibrarySection,
        items: impl IntoIterator<Item = &'a MediaItem>,
    ) -> Self {
        if section.media_type != "show" || section.agent.as_deref() != Some(SERIES_AGENT) {
            return Self::default();
        }
        let keys: Vec<_> = items
            .into_iter()
            .filter_map(|item| {
                if item.library_section_id.as_deref()? != section.key {
                    return None;
                }
                let key = if item.media_type == "show" {
                    plex_guid(item, "plex://show/")?;
                    item.rating_key.as_str()
                } else {
                    coordinates(item)?;
                    item.grandparent_rating_key.as_deref()?
                };
                (key.len() <= 64 && valid_key(key)).then_some(key)
            })
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let mut shows = BTreeMap::new();
        for keys in keys.chunks(32) {
            let Ok(page) = connection
                .client
                .get_container_with_query::<ShowPage>(
                    &format!("/library/metadata/{}", keys.join(",")),
                    &[("includeGuids", "1"), ("includePreferences", "1")],
                )
                .await
            else {
                continue;
            };
            for show in page.metadata {
                let native = &show.native;
                if native.media_type == "show"
                    && native.library_section_id.as_deref() == Some(section.key.as_str())
                    && keys.contains(&native.rating_key.as_str())
                {
                    shows
                        .entry(native.rating_key.clone())
                        .and_modify(|entry| *entry = None)
                        .or_insert(Some(show));
                }
            }
        }
        let prefs = if shows
            .values()
            .flatten()
            .any(|show| matches!(show.series_preference(), Some(Preference::Inherit)))
            && valid_key(&section.key)
        {
            connection
                .client
                .get_container::<Value>(&format!("/library/sections/{}/prefs", section.key))
                .await
                .ok()
        } else {
            None
        };
        let section_order = prefs.as_ref().and_then(|prefs| {
            match Preference::parse(preference_value(prefs).ok()??)? {
                Preference::Inherit => Some("tmdbAiring"),
                Preference::Explicit(value) => Some(value),
            }
        });
        Self {
            section: section.key.clone(),
            shows: shows
                .into_iter()
                .filter_map(|(key, show)| Some((key, show?.bind(section_order)?)))
                .collect(),
        }
    }

    pub(super) fn address(&self, item: &MediaItem) -> Option<ContentAddress> {
        if item.library_section_id.as_deref()? != self.section {
            return None;
        }
        if item.media_type == "show" {
            let show = self.shows.get(&item.rating_key)?;
            if item.guid.as_ref()? != &show.guid
                || show.order.series_ids(item).any(|id| id != show.id)
            {
                return None;
            }
            return Some(ContentAddress::reference(show.order.reference(show.id)));
        }
        let coordinates = coordinates(item)?;
        let show = self.shows.get(item.grandparent_rating_key.as_ref()?)?;
        if item
            .grandparent_guid
            .as_ref()
            .is_some_and(|guid| guid != &show.guid)
        {
            return None;
        }
        Some(ContentAddress::selection(
            show.order.selection(show.id, coordinates),
        ))
    }
}

impl Show {
    fn bind(self, section_order: Option<&str>) -> Option<BoundShow> {
        plex_guid(&self.native, "plex://show/")?;
        let selected = match self.series_preference()? {
            Preference::Inherit => section_order?,
            Preference::Explicit(value) => value,
        };
        let order = match (selected, self.order_source(selected)?) {
            ("tmdbAiring", None | Some("tmdb")) => Order::TmdbAired,
            ("aired" | "tvdbAiring", Some("tvdb")) => Order::TvdbAired,
            ("dvd" | "tvdbDvd", Some("tvdb")) => Order::TvdbDvd,
            ("absolute" | "tvdbAbsolute", Some("tvdb")) => Order::TvdbAbsolute,
            _ => return None,
        };
        let id = {
            let mut matching = order.series_ids(&self.native);
            let id = matching.next()?;
            matching.all(|other| other == id).then_some(id)?
        };
        Some(BoundShow {
            id,
            order,
            guid: self.native.guid?,
        })
    }

    fn series_preference(&self) -> Option<Preference<'_>> {
        let direct = self.agent_fields.get("showOrdering");
        let setting = match self.agent_fields.get("Preferences") {
            None | Some(Value::Null) => None,
            Some(prefs) => preference_value(prefs).ok()?,
        };
        match (direct, setting) {
            (Some(a), Some(b)) if Preference::parse(a)? != Preference::parse(b)? => None,
            (Some(value), _) | (_, Some(value)) => Preference::parse(value),
            (None, None) => Some(Preference::Inherit),
        }
    }

    fn order_source(&self, selected: &str) -> Option<Option<&str>> {
        let Some(types) = self.agent_fields.get("SeasonType") else {
            return Some(None);
        };
        let mut matches = types
            .as_array()?
            .iter()
            .filter(|entry| entry["id"].as_str() == Some(selected));
        let Some(entry) = matches.next() else {
            return Some(None);
        };
        if matches.next().is_some() {
            return None;
        }
        entry["source"].as_str().map(Some)
    }
}

impl<'a> Preference<'a> {
    fn parse(value: &'a Value) -> Option<Self> {
        match value {
            Value::Null => Some(Self::Inherit),
            Value::String(value) if value.is_empty() => Some(Self::Inherit),
            Value::String(value) => Some(Self::Explicit(value)),
            _ => None,
        }
    }
}

fn coordinates(item: &MediaItem) -> Option<Coordinates> {
    if item.media_type != "episode" {
        return None;
    }
    plex_guid(item, "plex://episode/")?;
    Some(Coordinates {
        season: u64::try_from(item.parent_index?).ok()?,
        episode: u64::try_from(item.index?).ok()?,
    })
}

fn preference_value(prefs: &Value) -> Result<Option<&Value>, ()> {
    let Some(settings) = prefs.as_object().ok_or(())?.get("Setting") else {
        return Ok(None);
    };
    let mut settings = settings
        .as_array()
        .ok_or(())?
        .iter()
        .filter(|setting| setting["id"].as_str() == Some("showOrdering"));
    let Some(setting) = settings.next() else {
        return Ok(None);
    };
    if settings.next().is_some() {
        return Err(());
    }
    setting.get("value").map(Some).ok_or(())
}

fn plex_guid<'a>(item: &'a MediaItem, scheme: &str) -> Option<&'a str> {
    let key = item.guid.as_deref()?.strip_prefix(scheme)?;
    valid_key(key).then_some(key)
}
