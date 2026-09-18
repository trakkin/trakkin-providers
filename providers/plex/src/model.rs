use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct MediaContainerEnvelope<T> {
    pub media_container: T,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerInfo {
    pub machine_identifier: String,
    #[serde(default)]
    pub friendly_name: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub updated_at: i64,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibrarySections {
    #[serde(rename = "Directory", default)]
    pub directories: Vec<LibrarySection>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibrarySection {
    pub key: String,
    #[serde(default)]
    pub uuid: String,
    pub title: String,
    #[serde(rename = "type")]
    pub media_type: String,
    #[serde(default)]
    pub updated_at: i64,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MetadataContainer {
    #[serde(default)]
    pub size: usize,
    #[serde(default)]
    pub offset: usize,
    pub total_size: Option<usize>,
    #[serde(rename = "Metadata", default)]
    pub metadata: Vec<MediaItem>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaItem {
    pub rating_key: String,
    #[serde(
        rename = "librarySectionID",
        default,
        deserialize_with = "deserialize_section_id"
    )]
    pub library_section_id: Option<String>,
    #[serde(default)]
    pub key: String,
    pub parent_rating_key: Option<String>,
    pub guid: Option<String>,
    #[serde(rename = "type")]
    pub media_type: String,
    pub title: String,
    pub parent_title: Option<String>,
    pub grandparent_title: Option<String>,
    pub updated_at: Option<i64>,
    pub index: Option<i64>,
    pub view_count: Option<i64>,
    pub view_offset: Option<i64>,
    pub last_viewed_at: Option<i64>,
    #[serde(rename = "Guid", default)]
    pub guids: Vec<PlexGuid>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PlexGuid {
    pub id: String,
}

fn deserialize_section_id<'de, Deserializer>(
    deserializer: Deserializer,
) -> Result<Option<String>, Deserializer::Error>
where
    Deserializer: serde::Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    match value {
        None => Ok(None),
        Some(serde_json::Value::String(value)) => Ok(Some(value)),
        Some(serde_json::Value::Number(value)) if value.is_u64() => Ok(Some(value.to_string())),
        _ => Err(serde::de::Error::custom(
            "invalid Plex library section identity",
        )),
    }
}
