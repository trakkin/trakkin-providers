use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

use serde::Deserialize;
use serde_json::Value;
use trakkin_provider_sdk::library::ContentAddress;

use super::{PlexConnection, library::valid_key};
use crate::{
    mapping::{
        self, TMDB_REFERENCE_NAMESPACE, TVDB_REFERENCE_NAMESPACE, number, numeric_identifier,
    },
    model::{LibrarySection, MediaItem},
};

const ADDRESS_READ_BUDGET: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Eq, PartialEq)]
enum Agent {
    Series,
    LegacyTmdb,
    LegacyTvdb,
}

#[derive(Clone, Copy)]
enum Order {
    TmdbAired,
    TvdbAired,
    TvdbDvd,
    TvdbAbsolute,
}

struct Coordinates {
    show: Option<u64>,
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
    agent: Option<Agent>,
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

impl Agent {
    fn for_section(section: &LibrarySection) -> Option<Self> {
        match (section.media_type.as_str(), section.agent.as_deref()?) {
            ("show", "tv.plex.agents.series") => Some(Self::Series),
            ("show", "com.plexapp.agents.themoviedb") => Some(Self::LegacyTmdb),
            ("show", "com.plexapp.agents.thetvdb") => Some(Self::LegacyTvdb),
            _ => None,
        }
    }

    fn legacy_path(self, item: &MediaItem) -> Option<&str> {
        let scheme = match self {
            Self::Series => return None,
            Self::LegacyTmdb => "com.plexapp.agents.themoviedb://",
            Self::LegacyTvdb => "com.plexapp.agents.thetvdb://",
        };
        let path = item.guid.as_deref()?.strip_prefix(scheme)?;
        Some(path.split_once('?').map_or(path, |(path, _)| path))
    }

    fn episode(self, item: &MediaItem) -> Option<Coordinates> {
        if item.media_type != "episode" {
            return None;
        }
        if self == Self::Series {
            plex_guid(item, "plex://episode/")?;
            return Some(Coordinates {
                show: None,
                season: u64::try_from(item.parent_index?).ok()?,
                episode: u64::try_from(item.index?).ok()?,
            });
        }
        let mut parts = self.legacy_path(item)?.split('/');
        let show = numeric_identifier(parts.next()?)?;
        let season = number(parts.next()?)?;
        let episode = number(parts.next()?)?;
        if parts.next().is_some()
            || !agrees(item.parent_index, season)
            || !agrees(item.index, episode)
        {
            return None;
        }
        Some(Coordinates {
            show: Some(show),
            season,
            episode,
        })
    }

    fn bind(self, show: Show, section_order: Option<&str>) -> Option<BoundShow> {
        let native = &show.native;
        let (id, order) = match self {
            Self::LegacyTmdb => (
                numeric_identifier(self.legacy_path(native)?)?,
                Order::TmdbAired,
            ),
            Self::LegacyTvdb => (
                numeric_identifier(self.legacy_path(native)?)?,
                Order::TvdbAired,
            ),
            Self::Series => {
                plex_guid(native, "plex://show/")?;
                let selected = match show.series_preference()? {
                    Preference::Inherit => section_order?,
                    Preference::Explicit(value) => value,
                };
                let order = match (selected, show.order_source(selected)?) {
                    ("tmdbAiring", None | Some("tmdb")) => Order::TmdbAired,
                    ("aired" | "tvdbAiring", Some("tvdb")) => Order::TvdbAired,
                    ("dvd" | "tvdbDvd", Some("tvdb")) => Order::TvdbDvd,
                    ("absolute" | "tvdbAbsolute", Some("tvdb")) => Order::TvdbAbsolute,
                    _ => return None,
                };
                let mut matching = order.series_ids(native);
                let id = matching.next()?;
                matching.all(|other| other == id).then_some((id, order))?
            }
        };
        Some(BoundShow {
            guid: show.native.guid?,
            id,
            order,
        })
    }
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
        tokio::time::timeout(ADDRESS_READ_BUDGET, Self::load(connection, section, items))
            .await
            .unwrap_or_default()
    }

    async fn load<'a>(
        connection: &PlexConnection,
        section: &LibrarySection,
        items: impl IntoIterator<Item = &'a MediaItem>,
    ) -> Self {
        let Some(agent) = Agent::for_section(section) else {
            return Self::default();
        };
        let keys: Vec<_> = items
            .into_iter()
            .filter_map(|item| {
                if item.library_section_id.as_deref()? != section.key {
                    return None;
                }
                let key = if agent == Agent::Series && item.media_type == "show" {
                    plex_guid(item, "plex://show/")?;
                    item.rating_key.as_str()
                } else {
                    agent.episode(item)?;
                    item.grandparent_rating_key.as_deref()?
                };
                (key.len() <= 64 && valid_key(key)).then_some(key)
            })
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let mut shows = BTreeMap::new();
        let mut query = vec![("includeGuids", "1")];
        if agent == Agent::Series {
            query.push(("includePreferences", "1"));
        }
        for keys in keys.chunks(32) {
            let Ok(page) = connection
                .client
                .get_container_with_query::<ShowPage>(
                    &format!("/library/metadata/{}", keys.join(",")),
                    &query,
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
        let prefs = if agent == Agent::Series
            && shows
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
            agent: Some(agent),
            section: section.key.clone(),
            shows: shows
                .into_iter()
                .filter_map(|(key, show)| Some((key, agent.bind(show?, section_order)?)))
                .collect(),
        }
    }

    pub(super) fn address(&self, item: &MediaItem) -> Option<ContentAddress> {
        if item.library_section_id.as_deref()? != self.section {
            return None;
        }
        let agent = self.agent?;
        if agent == Agent::Series && item.media_type == "show" {
            let show = self.shows.get(&item.rating_key)?;
            if item.guid.as_ref()? != &show.guid
                || show.order.series_ids(item).any(|id| id != show.id)
            {
                return None;
            }
            return Some(ContentAddress::reference(show.order.reference(show.id)));
        }
        let coordinates = agent.episode(item)?;
        let show = self.shows.get(item.grandparent_rating_key.as_ref()?)?;
        if item
            .grandparent_guid
            .as_ref()
            .is_some_and(|guid| guid != &show.guid)
            || coordinates.show.is_some_and(|id| id != show.id)
        {
            return None;
        }
        Some(ContentAddress::selection(
            show.order.selection(show.id, coordinates),
        ))
    }
}

impl Show {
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

fn agrees(index: Option<i64>, expected: u64) -> bool {
    index.is_none_or(|index| u64::try_from(index) == Ok(expected))
}
