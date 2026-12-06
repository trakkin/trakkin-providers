use trakkin_provider_sdk::control::{ControlResult, model::*};

use super::{
    AniListAdapter,
    errors::{native_failure, operation_failure},
    library_domain,
};
use crate::{mapping, model::Viewer};

const MAX_ASSET_BYTES: u64 = 2 * 1024 * 1024;
const ASSET_CONTENT_TYPES: &[&str] = &["image/jpeg", "image/png", "image/webp", "image/gif"];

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

impl AniListAdapter {
    pub(super) async fn read_asset_content(
        &self,
        owner: AssetOwner,
        asset_key: Key,
        maximum_bytes: u64,
    ) -> ControlResult<ReadAssetResult> {
        let session = self.session().await?;
        let valid_owner = match owner {
            AssetOwner::Connection => viewer_artwork(&session.viewer)
                .iter()
                .any(|asset| asset.key == asset_key),
            AssetOwner::Item { source, .. } => library_domain(&source, session.viewer.id).is_some(),
            AssetOwner::Source(_) => false,
        };
        if !valid_owner {
            return Err(operation_failure(
                FailureKind::InvalidInput,
                "invalid_artwork_owner",
                "artwork request is invalid",
            ));
        }
        let value = (asset_key.namespace == mapping::KEY_NAMESPACE)
            .then_some(asset_key.value.as_str())
            .and_then(|value| value.strip_prefix("artwork:"))
            .and_then(|value| value.split_once(':').map(|(_, url)| url))
            .ok_or_else(|| {
                operation_failure(
                    FailureKind::InvalidInput,
                    "invalid_artwork_key",
                    "artwork key is invalid",
                )
            })?;
        let maximum_bytes = maximum_bytes.min(MAX_ASSET_BYTES);
        let (content, content_type) = session
            .client
            .read_artwork(value, maximum_bytes)
            .await
            .map_err(native_failure)?;
        let result = ReadAssetResult {
            content,
            content_type,
            cache_control: "private, max-age=86400".into(),
        };
        result
            .validate(maximum_bytes, ASSET_CONTENT_TYPES)
            .map_err(|_| {
                operation_failure(
                    FailureKind::InvalidData,
                    "invalid_artwork_response",
                    "artwork response is invalid",
                )
            })?;
        Ok(result)
    }
}

pub(super) fn viewer_artwork(viewer: &Viewer) -> Vec<BinaryAssetReference> {
    let icon = viewer
        .avatar
        .as_ref()
        .and_then(|avatar| avatar.large.as_ref().or(avatar.medium.as_ref()));
    [("icon", icon), ("banner", viewer.banner_image.as_ref())]
        .into_iter()
        .filter_map(|(kind, url)| {
            let url = url.filter(|url| !url.is_empty())?;
            Some(BinaryAssetReference {
                key: mapping::key(format!("artwork:{kind}:{url}")),
                kind: Term {
                    namespace: "dev.trakkin.artwork".into(),
                    name: kind.into(),
                },
            })
        })
        .collect()
}
