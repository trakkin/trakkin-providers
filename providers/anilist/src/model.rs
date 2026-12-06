use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Eq, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Viewer {
    pub id: u32,
    pub name: String,
    pub media_list_options: Option<ListOptions>,
    pub avatar: Option<UserAvatar>,
    pub banner_image: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListOptions {
    pub anime_list: Option<TypeOptions>,
    pub manga_list: Option<TypeOptions>,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TypeOptions {
    pub custom_lists: Option<Vec<String>>,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize)]
pub struct UserAvatar {
    pub large: Option<String>,
    pub medium: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListEntry {
    pub id: u32,
    pub user_id: u32,
    pub media_id: u32,
    pub status: Option<String>,
    pub progress: Option<u32>,
    pub progress_volumes: Option<u32>,
    pub score: Option<serde_json::Number>,
    pub repeat: Option<u32>,
    pub private: Option<bool>,
    #[serde(default, deserialize_with = "note")]
    pub notes: Option<String>,
    pub custom_lists: Option<BTreeMap<String, bool>>,
    pub updated_at: Option<i64>,
    pub started_at: Option<FuzzyDate>,
    pub completed_at: Option<FuzzyDate>,
    pub media: Option<Media>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct FuzzyDate {
    pub year: Option<i32>,
    pub month: Option<i32>,
    pub day: Option<i32>,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Media {
    pub id: u32,
    pub id_mal: Option<u32>,
    #[serde(rename = "type")]
    pub media_type: Option<String>,
    pub episodes: Option<u32>,
    pub chapters: Option<u32>,
    pub volumes: Option<u32>,
    pub status: Option<String>,
    pub title: Option<Title>,
    pub description: Option<String>,
    #[serde(default)]
    pub genres: Vec<String>,
    pub format: Option<String>,
    pub season_year: Option<u32>,
    pub duration: Option<u32>,
    pub cover_image: Option<CoverImage>,
    pub banner_image: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CoverImage {
    pub extra_large: Option<String>,
    pub large: Option<String>,
    pub medium: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Title {
    pub user_preferred: Option<String>,
    pub romaji: Option<String>,
    pub english: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub(crate) struct ViewerData {
    pub viewer: Option<Viewer>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub(crate) struct MediaData {
    pub media: Option<MediaLookup>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MediaLookup {
    #[serde(flatten)]
    pub media: Media,
    pub media_list_entry: Option<ListEntry>,
}

#[derive(Deserialize)]
pub(crate) struct SavedEntryData {
    #[serde(rename = "SaveMediaListEntry")]
    pub entry: Option<ListEntry>,
}

#[derive(Deserialize)]
pub(crate) struct CollectionData {
    #[serde(rename = "MediaListCollection")]
    pub collection: Option<Collection>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Collection {
    pub lists: Option<Vec<Option<ListGroup>>>,
    pub has_next_chunk: Option<bool>,
}

#[derive(Deserialize)]
pub(crate) struct ListGroup {
    pub entries: Option<Vec<Option<ListEntry>>>,
}

fn note<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    Ok(Some(
        Option::<String>::deserialize(deserializer)?.unwrap_or_default(),
    ))
}
