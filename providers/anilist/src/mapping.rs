use std::collections::BTreeMap;

use sha2::{Digest, Sha256};
use trakkin_provider_sdk::{
    common::ScalarValue,
    library::{self, Artwork, Extent, Key, MetadataField, Status, field, value},
};

use crate::model::{ListEntry, Media as NativeMedia};

pub const KEY_NAMESPACE: &str = "anilist";
pub const ANILIST: &str = "co.anilist";
pub const MYANIMELIST: &str = "net.myanimelist";

const STATUSES: [(Status, &str); 6] = [
    (Status::Active, "CURRENT"),
    (Status::Planning, "PLANNING"),
    (Status::Paused, "PAUSED"),
    (Status::Dropped, "DROPPED"),
    (Status::Completed, "COMPLETED"),
    (Status::Repeating, "REPEATING"),
];

#[derive(Clone, Copy)]
pub(crate) enum ProgressAxis {
    Episode,
    Chapter,
    Volume,
}

#[derive(Clone, Copy)]
pub(crate) enum MediaDomain {
    Anime,
    Manga,
}

pub(crate) fn native_status(status: i32) -> library::Result<&'static str> {
    STATUSES
        .into_iter()
        .find_map(|(key, name)| (key as i32 == status).then_some(name))
        .ok_or_else(library::Failure::unsupported)
}

impl ListEntry {
    fn status(&self) -> Option<Status> {
        let native = self.status.as_deref()?;
        STATUSES
            .into_iter()
            .find_map(|(key, name)| (name == native).then_some(key))
    }

    pub(crate) fn can_write_notes(&self) -> bool {
        self.private == Some(true) && self.notes.is_some()
    }
}

pub fn reference(id: u32) -> String {
    format!("{ANILIST}://media/{id}")
}

pub fn key(value: impl Into<String>) -> Key {
    Key::new(KEY_NAMESPACE, value)
}

pub fn media_key(id: u32) -> Key {
    Key::new(ANILIST, id.to_string())
}

fn plain_description(description: &str) -> Option<String> {
    let text = html2text::from_read_with_decorator(
        description.as_bytes(),
        usize::MAX,
        html2text::render::TrivialDecorator::new(),
    )
    .ok()?;
    let mut newlines = 0;
    let text: String = text
        .trim()
        .chars()
        .filter(|character| {
            if *character == '\n' {
                newlines += 1;
                newlines <= 2
            } else {
                newlines = 0;
                true
            }
        })
        .collect();
    (!text.is_empty()).then_some(text)
}

impl ProgressAxis {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Episode => "episode",
            Self::Chapter => "chapter",
            Self::Volume => "volume",
        }
    }

    pub(crate) fn mutation_variable(self) -> &'static str {
        match self {
            Self::Episode | Self::Chapter => "progress",
            Self::Volume => "progressVolumes",
        }
    }

    fn observed(self, entry: &ListEntry) -> Option<u32> {
        match self {
            Self::Episode | Self::Chapter => entry.progress,
            Self::Volume => entry.progress_volumes,
        }
    }

    fn finalized_extent(self, native: &NativeMedia) -> Option<u32> {
        if native.status.as_deref() != Some("FINISHED") {
            return None;
        }
        match self {
            Self::Episode => native.episodes,
            Self::Chapter => native.chapters,
            Self::Volume => native.volumes,
        }
        .filter(|&count| count > 0)
    }
}

impl MediaDomain {
    pub(crate) const ALL: [Self; 2] = [Self::Anime, Self::Manga];

    pub(crate) fn native_type(self) -> &'static str {
        match self {
            Self::Anime => "ANIME",
            Self::Manga => "MANGA",
        }
    }

    pub(crate) fn slug(self) -> &'static str {
        match self {
            Self::Anime => "anime",
            Self::Manga => "manga",
        }
    }

    pub(crate) fn custom_lists(self, viewer: &crate::model::Viewer) -> &[String] {
        viewer
            .media_list_options
            .as_ref()
            .and_then(|options| match self {
                Self::Anime => options.anime_list.as_ref(),
                Self::Manga => options.manga_list.as_ref(),
            })
            .and_then(|options| options.custom_lists.as_deref())
            .unwrap_or_default()
    }

    pub(crate) fn entry_profile(self, private: bool) -> String {
        if private {
            format!("{}-private", self.profile_id())
        } else {
            self.profile_id().into()
        }
    }

    pub(crate) fn profile_id(self) -> &'static str {
        match self {
            Self::Anime => "episode-progress",
            Self::Manga => "chapter-volume-progress",
        }
    }

    pub(crate) fn display_name(self) -> &'static str {
        match self {
            Self::Anime => "Anime",
            Self::Manga => "Manga",
        }
    }

    pub(crate) fn axes(self) -> &'static [ProgressAxis] {
        match self {
            Self::Anime => &[ProgressAxis::Episode],
            Self::Manga => &[ProgressAxis::Chapter, ProgressAxis::Volume],
        }
    }

    pub(crate) fn activity_axis(self) -> ProgressAxis {
        self.axes()[0]
    }
}

pub(crate) fn item(
    domain: MediaDomain,
    native: &NativeMedia,
    entry: Option<&ListEntry>,
) -> library::Item {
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
    let extents = domain
        .axes()
        .iter()
        .filter_map(|&axis| {
            let finalized = axis.finalized_extent(native);
            let observed = entry.and_then(|entry| axis.observed(entry));
            let count = finalized.or(observed)?;
            Some(Extent {
                axis: axis.name().into(),
                count,
                complete: finalized.is_some(),
            })
        })
        .collect();
    let mut metadata = BTreeMap::new();
    for (key, label, value) in [
        (
            "description",
            "Description",
            native.description.as_deref().and_then(plain_description),
        ),
        ("type", "Type", Some(domain.native_type().into())),
        ("format", "Format", native.format.clone()),
        ("release_status", "Release status", native.status.clone()),
    ] {
        if let Some(value) = value {
            metadata.insert(
                key.into(),
                metadata_field(label, [ScalarValue::Text(value)]),
            );
        }
    }
    if let Some(year) = native.season_year {
        metadata.insert(
            "year".into(),
            metadata_field("Year", [ScalarValue::Integer(year.into())]),
        );
    }
    if !native.genres.is_empty() {
        metadata.insert(
            "genres".into(),
            metadata_field(
                "Genres",
                native.genres.iter().cloned().map(ScalarValue::Text),
            ),
        );
    }
    let cover = native.cover_image.as_ref().and_then(|cover| {
        cover
            .extra_large
            .as_ref()
            .or(cover.large.as_ref())
            .or(cover.medium.as_ref())
    });
    let thumbnail = native
        .cover_image
        .as_ref()
        .and_then(|cover| cover.medium.as_ref());
    let artwork = [
        ("poster", cover),
        ("thumbnail", thumbnail),
        ("banner", native.banner_image.as_ref()),
    ]
    .into_iter()
    .filter_map(|(kind, url)| {
        let url = url.filter(|url| !url.is_empty())?;
        Some(Artwork {
            key: Some(Key::new("anilist", format!("artwork:{kind}:{url}"))),
            kind: kind.into(),
        })
    })
    .collect();
    let addresses = identity(&reference, domain);
    let alternates = native
        .id_mal
        .filter(|id| *id > 0)
        .map(|id| identity(&format!("{MYANIMELIST}://{}/{id}", domain.slug()), domain))
        .unwrap_or_default();
    library::Item {
        key: native.id.to_string(),
        capability_profile: domain.entry_profile(entry.is_some_and(ListEntry::can_write_notes)),
        title,
        metadata,
        addresses,
        alternates,
        artwork,
        extents,
        state: Some(state(domain, entry)),
        ..Default::default()
    }
}

fn identity(reference: &str, domain: MediaDomain) -> Vec<library::ContentAddress> {
    std::iter::once(library::ContentAddress::reference(reference))
        .chain(
            domain
                .axes()
                .iter()
                .map(|axis| library::ContentAddress::counter(reference, axis.name(), axis.name())),
        )
        .collect()
}

fn metadata_field(label: &str, values: impl IntoIterator<Item = ScalarValue>) -> MetadataField {
    MetadataField {
        label: label.into(),
        values: values.into_iter().map(Into::into).collect(),
    }
}

fn state(domain: MediaDomain, entry: Option<&ListEntry>) -> library::State {
    use library::Observation;
    let Some(entry) = entry else {
        return library::State {
            tracked: false,
            revision: Some("absent".into()),
            fields: vec![Observation::membership("tracked", false)],
        };
    };
    let mut fields = vec![Observation::membership("tracked", true)];
    if let Some(lists) = &entry.custom_lists {
        fields.extend(
            lists
                .iter()
                .map(|(name, member)| Observation::membership(format!("custom:{name}"), *member)),
        );
    }
    if let Some(note) = &entry.notes {
        fields.push(if note.is_empty() {
            Observation::empty(field::Kind::Note(()))
        } else {
            Observation::new(field::Kind::Note(()), value::Kind::Text(note.clone()))
        });
    }
    for axis in domain.axes() {
        if let Some(progress) = axis.observed(entry) {
            fields.push(Observation::new(
                field::Kind::Progress(axis.name().into()),
                value::Kind::Count(progress),
            ));
        }
    }
    let status = entry.status();
    if let Some(status) = status {
        fields.push(Observation::membership(
            "planned",
            status == Status::Planning,
        ));
        fields.push(Observation::new(
            field::Kind::Status(()),
            value::Kind::Status(status as i32),
        ));
    }
    if let Some(total) = entry
        .repeat
        .filter(|repeats| {
            *repeats > 0 || matches!(status, Some(Status::Completed | Status::Repeating))
        })
        .and_then(|repeats| repeats.checked_add(1))
    {
        fields.push(Observation::new(
            field::Kind::Completions(()),
            value::Kind::Count(total),
        ));
    }
    if let Some(score) = &entry.score {
        fields.push(if score.as_f64() == Some(0.0) {
            Observation::empty(field::Kind::Rating(()))
        } else {
            Observation::new(
                field::Kind::Rating(()),
                value::Kind::Rating(score.to_string()),
            )
        });
    }
    for (kind, date) in [
        (field::Kind::Started(()), &entry.started_at),
        (field::Kind::Finished(()), &entry.completed_at),
    ] {
        if let Some(date) = date {
            if let (Some(year), Some(month), Some(day)) = (date.year, date.month, date.day) {
                if let Ok(date) = trakkin_provider_sdk::common::CalendarDate::new(year, month, day)
                {
                    fields.push(Observation::new(
                        kind,
                        value::Kind::Moment(library::Moment {
                            kind: Some(library::moment::Kind::Date(date)),
                        }),
                    ));
                }
            } else if date.year.is_none() && date.month.is_none() && date.day.is_none() {
                fields.push(Observation::empty(kind));
            }
        }
    }
    let revision = hex::encode(Sha256::digest(
        serde_json::to_vec(&(
            entry.id,
            entry.progress,
            entry.progress_volumes,
            &entry.score,
            &entry.status,
            entry.repeat,
            &entry.started_at,
            &entry.completed_at,
            entry.private,
            &entry.notes,
            &entry.custom_lists,
            entry.updated_at,
        ))
        .expect("native state serializes"),
    ));
    library::State {
        tracked: true,
        revision: Some(revision),
        fields,
    }
}
