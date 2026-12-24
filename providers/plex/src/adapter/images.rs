use trakkin_provider_sdk::control::{ControlResult, Failure, model::*};

use super::{
    PlexAdapter,
    errors::{image_source_failure, operation_failure, plex_failure},
    library::valid_key,
};
use crate::{client::PlexError, mapping, model::MetadataContainer};

// Plex joins four posters into a library's composite at the size requested.
const COMPOSITE_SIZE: &[(&str, &str)] = &[("width", "256"), ("height", "256")];

impl PlexAdapter {
    pub(super) async fn image(
        &self,
        image: ImageReference,
        maximum_bytes: u64,
    ) -> ControlResult<Image> {
        let connection = self.connection().await?;
        let (path, query) = match image {
            ImageReference::SourceIcon { source, key } if key == mapping::COMPOSITE => {
                let section = Self::resolve_source_section(&connection, &source)
                    .await
                    .map_err(image_source_failure)?;
                (section.composite, COMPOSITE_SIZE)
            }
            ImageReference::ItemArtwork { source, item, key } => {
                Self::resolve_source_section(&connection, &source)
                    .await
                    .map_err(image_source_failure)?;
                if !valid_key(&item) {
                    return Err(operation_failure(
                        FailureKind::InvalidInput,
                        "invalid_item_key",
                        "The Plex item key is invalid.",
                    ));
                }
                let item = connection
                    .client
                    .get_container::<MetadataContainer>(&format!("/library/metadata/{item}"))
                    .await
                    .map_err(image_failure)?
                    .metadata
                    .into_iter()
                    .next();
                let path = match key.as_str() {
                    mapping::THUMB => item.and_then(|item| item.thumb),
                    mapping::ART => item.and_then(|item| item.art),
                    _ => return Err(invalid_image_key()),
                };
                (path, &[][..])
            }
            _ => return Err(invalid_image_key()),
        };
        let path = path
            .filter(|path| !path.is_empty())
            .ok_or_else(|| image_failure(PlexError::ImageNotFound))?;
        let (content, content_type) = connection
            .client
            .get_bytes(&path, query, maximum_bytes)
            .await
            .map_err(image_failure)?;
        Ok(Image {
            content,
            content_type,
        })
    }
}

fn image_failure(error: PlexError) -> Failure {
    plex_failure(
        &error,
        "image_read_failed",
        "The Plex image could not be read.",
    )
}

fn invalid_image_key() -> Failure {
    operation_failure(
        FailureKind::InvalidInput,
        "invalid_image_key",
        "The Plex image key is invalid.",
    )
}
