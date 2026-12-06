use sha2::{Digest, Sha256};
use trakkin_provider_sdk::control::{ControlResult, model::*};

use super::{
    PlexAdapter,
    errors::{asset_source_failure, operation_failure, plex_failure},
};
use crate::{
    client::PlexError,
    mapping,
    model::{LibrarySection, MetadataContainer},
};

const MAX_ASSET_BYTES: u64 = 16 * 1024 * 1024;
const ASSET_CONTENT_TYPES: &[&str] = &["image/jpeg", "image/png", "image/webp", "image/gif"];
const CONNECTION_ICON: &[u8] = include_bytes!("../../assets/plex.png");

impl PlexAdapter {
    pub(super) async fn read_asset_content(
        &self,
        owner: AssetOwner,
        asset_key: Key,
        maximum_bytes: u64,
    ) -> ControlResult<ReadAssetResult> {
        let connection = self.connection().await?;
        let maximum_bytes = maximum_bytes.min(MAX_ASSET_BYTES);
        let content = match owner {
            AssetOwner::Connection => {
                if asset_key != connection_icon().key {
                    Err(PlexError::AssetNotFound)
                } else if CONNECTION_ICON.len() as u64 > maximum_bytes {
                    Err(PlexError::AssetTooLarge)
                } else {
                    Ok((CONNECTION_ICON.to_vec(), "image/png".to_owned()))
                }
            }
            AssetOwner::Source(source) => {
                let section = Self::resolve_source_section(&connection, &source)
                    .await
                    .map_err(asset_source_failure)?;
                match section_artwork(&section)
                    .into_iter()
                    .find(|(asset, _)| asset.key == asset_key)
                {
                    Some((_, path)) => connection.client.get_bytes(&path, maximum_bytes).await,
                    None => Err(PlexError::AssetNotFound),
                }
            }
            AssetOwner::Item { source, entity } => {
                Self::resolve_source_section(&connection, &source)
                    .await
                    .map_err(asset_source_failure)?;
                let rating_key = entity.value.as_str();
                if entity.namespace != "item"
                    && entity.namespace != format!("plex.{}", connection.server.machine_identifier)
                    || rating_key.is_empty()
                    || !rating_key
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
                {
                    return Err(operation_failure(
                        FailureKind::InvalidInput,
                        "invalid_item_key",
                        "Provider item key belongs to another Plex server or is invalid.",
                    ));
                }
                let asset_kind = mapping::asset_kind(&asset_key).ok_or_else(|| {
                    operation_failure(
                        FailureKind::InvalidInput,
                        "invalid_asset_key",
                        "The Plex asset key is invalid.",
                    )
                })?;
                let path = connection
                    .client
                    .get_container::<MetadataContainer>(&format!("/library/metadata/{rating_key}"))
                    .await
                    .ok()
                    .and_then(|container| container.metadata.into_iter().next())
                    .and_then(|item| match asset_kind {
                        "poster" => item.thumb,
                        "backdrop" => item.art,
                        _ => None,
                    });
                match path {
                    Some(path) => connection.client.get_bytes(&path, maximum_bytes).await,
                    None => Err(PlexError::AssetNotFound),
                }
            }
        };
        let (content, content_type) = content.map_err(|error| {
            plex_failure(
                &error,
                "asset_read_failed",
                "The Plex artwork could not be read.",
            )
        })?;
        let result = ReadAssetResult {
            content,
            content_type,
            cache_control: "private, max-age=86400".to_owned(),
        };
        result
            .validate(maximum_bytes, ASSET_CONTENT_TYPES)
            .map_err(|_| {
                operation_failure(
                    FailureKind::InvalidData,
                    "invalid_asset_response",
                    "The Plex artwork response is invalid.",
                )
            })?;
        Ok(result)
    }
}

pub(super) fn source_asset_capabilities() -> SourceCapabilities {
    SourceCapabilities {
        assets: Some(AssetCapability {
            maximum_bytes: MAX_ASSET_BYTES,
            content_types: ASSET_CONTENT_TYPES
                .iter()
                .map(|value| (*value).into())
                .collect(),
        }),
    }
}

pub(super) fn connection_icon() -> BinaryAssetReference {
    BinaryAssetReference {
        key: mapping::key("connection-icon"),
        kind: mapping::term("dev.trakkin.artwork", "icon"),
    }
}

pub(super) fn section_artwork(section: &LibrarySection) -> Vec<(BinaryAssetReference, String)> {
    [
        ("poster", &section.composite),
        ("icon", &section.thumb),
        ("backdrop", &section.art),
    ]
    .into_iter()
    .filter_map(|(kind, path)| {
        let path = path.as_ref().filter(|path| !path.is_empty())?;
        let digest = hex::encode(Sha256::digest(path.as_bytes()));
        let key = mapping::key(format!("section-art:{kind}:{digest}"));
        Some((
            BinaryAssetReference {
                key,
                kind: mapping::term("dev.trakkin.artwork", kind),
            },
            path.clone(),
        ))
    })
    .collect()
}
