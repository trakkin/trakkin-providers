use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct MediaContainerEnvelope<T> {
    pub media_container: T,
}

#[derive(Clone, Debug, Deserialize)]
pub struct LibrarySections {
    #[serde(rename = "Directory", default)]
    pub directories: Vec<LibrarySection>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct LibrarySection {
    pub key: String,
    pub title: String,
    #[serde(rename = "type")]
    pub media_type: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MetadataContainer {
    #[serde(default)]
    pub total_size: usize,
    #[serde(rename = "Metadata", default)]
    pub metadata: Vec<MediaItem>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaItem {
    pub rating_key: String,
    #[serde(default)]
    pub key: String,
    pub parent_rating_key: Option<String>,
    pub grandparent_rating_key: Option<String>,
    #[serde(rename = "type")]
    pub media_type: String,
    pub title: String,
    pub index: Option<i64>,
    pub parent_index: Option<i64>,
    pub view_count: Option<i64>,
    #[serde(rename = "Guid", default)]
    pub guids: Vec<PlexGuid>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PlexGuid {
    pub id: String,
}
