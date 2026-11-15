use trakkin_provider_sdk::library::{
    CapabilityProfile, Field, FieldProfile, ListProfile, RatingScale, field,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Capabilities {
    Rating,
    Playback,
    PlaybackWithHistory,
}

impl Capabilities {
    pub(crate) fn for_item(media_type: &str) -> Self {
        match media_type {
            "movie" | "episode" => Self::PlaybackWithHistory,
            "track" => Self::Playback,
            _ => Self::Rating,
        }
    }

    pub(crate) fn for_section(section_type: &str) -> impl Iterator<Item = Self> {
        let leaf = match section_type {
            "show" => Some(Self::for_item("episode")),
            "artist" => Some(Self::for_item("track")),
            _ => None,
        };
        std::iter::once(Self::for_item(section_type)).chain(leaf)
    }

    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Rating => "rating",
            Self::Playback => "playback",
            Self::PlaybackWithHistory => "playback-with-history",
        }
    }

    pub(crate) fn tracks_plays(self) -> bool {
        matches!(self, Self::Playback | Self::PlaybackWithHistory)
    }

    pub(crate) fn can_append_history(self) -> bool {
        self == Self::PlaybackWithHistory
    }

    pub(crate) fn profile(self) -> CapabilityProfile {
        let mut fields = vec![
            FieldProfile {
                field: Some(Field::new(field::Kind::Rating(()))),
                writable: true,
                clearable: true,
                scale: Some(rating_scale()),
                ..Default::default()
            },
            FieldProfile::membership(
                "library",
                ListProfile {
                    label: "Library".into(),
                    ..Default::default()
                },
                false,
            ),
        ];
        if self.tracks_plays() {
            fields.push(FieldProfile {
                field: Some(Field::new(field::Kind::Completed(()))),
                writable: true,
                ..Default::default()
            });
            fields.push(FieldProfile {
                field: Some(Field::new(field::Kind::Completions(()))),
                ..Default::default()
            });
        }
        CapabilityProfile {
            id: self.id().into(),
            fields,
            removable: false,
            creatable: false,
            append_history: self.can_append_history(),
        }
    }
}

pub(crate) fn rating_scale() -> RatingScale {
    RatingScale {
        minimum: "0".into(),
        maximum: "10".into(),
        step: "0.1".into(),
        minimum_exclusive: true,
    }
}
