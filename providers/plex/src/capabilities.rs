use trakkin_provider_sdk::library::{CapabilityProfile, Field, FieldProfile, field};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Capabilities {
    ReadOnly,
    Playback,
}

impl Capabilities {
    pub(crate) fn for_item(media_type: &str) -> Self {
        match media_type {
            "movie" | "episode" | "track" => Self::Playback,
            _ => Self::ReadOnly,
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
            Self::ReadOnly => "read-only",
            Self::Playback => "playback",
        }
    }

    pub(crate) fn tracks_plays(self) -> bool {
        self == Self::Playback
    }

    pub(crate) fn profile(self) -> CapabilityProfile {
        let mut fields = Vec::new();
        if self.tracks_plays() {
            fields.push(FieldProfile {
                field: Some(Field::new(field::Kind::Completed(()))),
                writable: true,
            });
        }
        CapabilityProfile {
            id: self.id().into(),
            fields,
            creatable: false,
        }
    }
}
