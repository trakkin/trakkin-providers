use std::collections::BTreeMap;

use sha2::{Digest, Sha256};
use trakkin_provider_sdk::{
    common::{CalendarDate, ScalarValue},
    library::{
        self, Artwork, ContentAddress, Extent, Item, Key, MetadataField, Observation, Result,
        State, Status, field, moment, value,
    },
};

use crate::{
    client::Error,
    model::{Domain, ListStatus, Media},
};

pub const KEY_NAMESPACE: &str = "myanimelist";
pub const NAMESPACE: &str = "net.myanimelist";

pub fn key(value: impl Into<String>) -> Key {
    Key::new(KEY_NAMESPACE, value)
}

fn statuses(domain: Domain) -> [(Status, &'static str); 5] {
    let (active, planned) = match domain {
        Domain::Anime => ("watching", "plan_to_watch"),
        Domain::Manga => ("reading", "plan_to_read"),
    };
    [
        (Status::Active, active),
        (Status::Planning, planned),
        (Status::Paused, "on_hold"),
        (Status::Dropped, "dropped"),
        (Status::Completed, "completed"),
    ]
}

pub fn native_status(domain: Domain, status: Status) -> Result<&'static str> {
    let status = if status == Status::Repeating {
        Status::Completed
    } else {
        status
    };
    statuses(domain)
        .into_iter()
        .find_map(|(key, name)| (status == key).then_some(name))
        .ok_or_else(library::Failure::unsupported)
}

impl ListStatus {
    fn status(&self, domain: Domain) -> Option<Status> {
        if self.repeating == Some(true) {
            return Some(Status::Repeating);
        }
        let raw = self.status.as_deref()?;
        statuses(domain)
            .into_iter()
            .find_map(|(key, name)| (raw == name).then_some(key))
    }

    pub fn completions(&self) -> Option<u32> {
        let repeats = self.repeats?;
        if repeats > 0
            || self.status.as_deref() == Some("completed")
            || self.repeating == Some(true)
        {
            repeats.checked_add(1)
        } else {
            None
        }
    }
}

pub fn item(domain: Domain, media: &Media, entry: Option<&ListStatus>) -> Result<Item> {
    if media.id == 0 || media.title.trim().is_empty() {
        return Err(Error::InvalidResponse.into());
    }
    let slug = domain.slug();
    let reference = format!("{NAMESPACE}://{slug}/{}", media.id);
    let mut addresses = vec![ContentAddress::reference(&reference)];
    let mut extents = Vec::new();
    for &axis in domain.axes() {
        addresses.push(ContentAddress::counter(
            &reference,
            axis.name(),
            axis.name(),
        ));
        let total = axis.total(media);
        if let Some(count) = total.or_else(|| entry.and_then(|e| axis.progress(e))) {
            extents.push(Extent {
                axis: axis.name().into(),
                count,
                complete: total.is_some(),
            });
        }
    }
    let mut artwork = Vec::new();
    if let Some(picture) = &media.main_picture {
        for (role, url) in [
            ("poster", picture.large.as_ref().or(picture.medium.as_ref())),
            ("thumbnail", picture.medium.as_ref()),
        ] {
            if let Some(url) = url.filter(|url| !url.is_empty()) {
                artwork.push(Artwork {
                    key: Some(key(format!("{slug}:{}:{url}", media.id))),
                    kind: role.into(),
                });
            }
        }
    }
    Ok(Item {
        key: media.id.to_string(),
        capability_profile: domain.profile_id().into(),
        title: media.title.clone(),
        metadata: metadata(domain, media),
        artwork,
        addresses,
        extents,
        state: Some(state(domain, entry)?),
        ..Default::default()
    })
}

fn metadata(domain: Domain, media: &Media) -> BTreeMap<String, MetadataField> {
    let mut fields = BTreeMap::new();
    for (key, label, text) in [
        ("type", "Type", Some(domain.slug())),
        ("description", "Description", media.synopsis.as_deref()),
        ("format", "Format", media.media_type.as_deref()),
        ("release_status", "Release status", media.status.as_deref()),
    ] {
        if let Some(text) = text.map(str::trim).filter(|s| !s.is_empty()) {
            fields.insert(
                key.into(),
                MetadataField {
                    label: label.into(),
                    values: vec![ScalarValue::Text(text.into()).into()],
                },
            );
        }
    }
    if let Some(year) = media
        .start_date
        .as_deref()
        .and_then(|date| date.split('-').next())
        .and_then(|year| year.parse::<i64>().ok())
        .filter(|year| (1..=9999).contains(year))
    {
        fields.insert(
            "year".into(),
            MetadataField {
                label: "Year".into(),
                values: vec![ScalarValue::Integer(year).into()],
            },
        );
    }
    if !media.genres.is_empty() {
        fields.insert(
            "genres".into(),
            MetadataField {
                label: "Genres".into(),
                values: media
                    .genres
                    .iter()
                    .map(|g| ScalarValue::Text(g.name.clone()).into())
                    .collect(),
            },
        );
    }
    fields
}

fn state(domain: Domain, entry: Option<&ListStatus>) -> Result<State> {
    use field::Kind::*;
    let Some(entry) = entry else {
        return Ok(State {
            tracked: false,
            fields: vec![Observation::membership("tracked", false)],
            revision: Some("absent".into()),
        });
    };
    let mut fields = vec![Observation::membership("tracked", true)];
    for &axis in domain.axes() {
        if let Some(count) = axis.progress(entry) {
            fields.push(Observation::new(
                Progress(axis.name().into()),
                value::Kind::Count(count),
            ));
        }
    }
    if let Some(note) = &entry.comments {
        fields.push(if note.is_empty() {
            Observation::empty(Note(()))
        } else {
            Observation::new(Note(()), value::Kind::Text(note.clone()))
        });
    }
    if let Some(status) = entry.status(domain) {
        fields.push(Observation::membership(
            "planned",
            status == library::Status::Planning,
        ));
        fields.push(Observation::new(
            Status(()),
            value::Kind::Status(status as i32),
        ));
    } else if entry.status.is_some()
        || domain
            .axes()
            .iter()
            .all(|axis| axis.progress(entry).is_none())
    {
        return Err(Error::InvalidResponse.into());
    }
    if let Some(total) = entry.completions() {
        fields.push(Observation::new(Completions(()), value::Kind::Count(total)));
    }
    if let Some(score) = entry.score {
        if score > 10 {
            return Err(Error::InvalidResponse.into());
        }
        fields.push(if score == 0 {
            Observation::empty(Rating(()))
        } else {
            Observation::new(Rating(()), value::Kind::Rating(score.to_string()))
        });
    }
    for (field, raw) in [
        (Started(()), &entry.start_date),
        (Finished(()), &entry.finish_date),
    ] {
        if let Some(date) = raw.as_deref().and_then(date) {
            fields.push(Observation::new(
                field,
                value::Kind::Moment(library::Moment {
                    kind: Some(moment::Kind::Date(date)),
                }),
            ));
        }
    }
    let bytes = serde_json::to_vec(entry).expect("list status serializes");
    Ok(State {
        tracked: true,
        revision: Some(hex::encode(Sha256::digest(bytes))),
        fields,
    })
}

fn date(text: &str) -> Option<CalendarDate> {
    let (year, rest) = text.split_once('-')?;
    let (month, day) = rest.split_once('-')?;
    CalendarDate::new(year.parse().ok()?, month.parse().ok()?, day.parse().ok()?).ok()
}
