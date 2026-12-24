use trakkin_provider_sdk::control::{ControlResult, model::*};

use super::{
    AniListAdapter,
    errors::{native_failure, operation_failure},
    library_domain,
};
use crate::model::Viewer;

impl AniListAdapter {
    pub(super) async fn image(
        &self,
        image: ImageReference,
        maximum_bytes: u64,
    ) -> ControlResult<Image> {
        let session = self.session().await?;
        let url = match image {
            ImageReference::ConnectionIcon(url)
                if connection_icon(&session.viewer).as_ref() == Some(&url) =>
            {
                url
            }
            ImageReference::ItemArtwork { source, key, .. }
                if library_domain(&source, session.viewer.id).is_some() =>
            {
                key
            }
            _ => {
                return Err(operation_failure(
                    FailureKind::InvalidInput,
                    "invalid_image",
                    "image request is invalid",
                ));
            }
        };
        let (content, content_type) = session
            .client
            .image(&url, maximum_bytes)
            .await
            .map_err(native_failure)?;
        Ok(Image {
            content,
            content_type,
        })
    }
}

pub(super) fn connection_icon(viewer: &Viewer) -> Option<String> {
    let avatar = viewer.avatar.as_ref()?;
    avatar
        .large
        .clone()
        .or_else(|| avatar.medium.clone())
        .filter(|url| !url.is_empty())
}
