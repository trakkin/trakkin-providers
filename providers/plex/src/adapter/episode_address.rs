use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;
use serde_json::Value;
use trakkin_provider_sdk::library::ContentAddress;

use super::{PlexConnection, library::valid_key};
use crate::{
    mapping::{self, TMDB_REFERENCE_NAMESPACE, numeric_identifier},
    model::{LibrarySection, MediaItem},
};

const SERIES_AGENT: &str = "tv.plex.agents.series";

struct Coordinates {
    season: u64,
    episode: u64,
}

struct BoundShow {
    guid: String,
    id: u64,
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
                coordinates(item)?;
                let key = item.grandparent_rating_key.as_deref()?;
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
        let coordinates = coordinates(item)?;
        let show = self.shows.get(item.grandparent_rating_key.as_ref()?)?;
        if item
            .grandparent_guid
            .as_ref()
            .is_some_and(|guid| guid != &show.guid)
        {
            return None;
        }
        Some(ContentAddress::selection(format!(
            "{TMDB_REFERENCE_NAMESPACE}://tv/{} :: episode(season={}, episode={})",
            show.id, coordinates.season, coordinates.episode
        )))
    }
}

impl Show {
    fn bind(self, section_order: Option<&str>) -> Option<BoundShow> {
        plex_guid(&self.native, "plex://show/")?;
        let selected = match self.series_preference()? {
            Preference::Inherit => section_order?,
            Preference::Explicit(value) => value,
        };
        if selected != "tmdbAiring" {
            return None;
        }
        let id = {
            let mut matching = series_ids(&self.native);
            let id = matching.next()?;
            matching.all(|other| other == id).then_some(id)?
        };
        Some(BoundShow {
            id,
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

fn series_ids(item: &MediaItem) -> impl Iterator<Item = u64> + '_ {
    let prefix = format!("{TMDB_REFERENCE_NAMESPACE}://tv/");
    mapping::alternate_ids(item)
        .filter_map(move |reference| numeric_identifier(reference.strip_prefix(&prefix)?))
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
