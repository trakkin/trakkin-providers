use reqwest::Url;
use trakkin_provider_sdk::{
    common::Failure,
    control::{ControlResult, model::*},
};

use super::{MyAnimeListAdapter, library::item_id};
use crate::{
    client::Error,
    mapping::{KEY_NAMESPACE, key},
    model::Viewer,
};

const MAX_BYTES: u64 = 2 * 1024 * 1024;
const TYPES: &[&str] = &["image/jpeg", "image/png", "image/webp", "image/gif"];

pub(super) fn capabilities() -> SourceCapabilities {
    SourceCapabilities {
        assets: Some(AssetCapability {
            maximum_bytes: MAX_BYTES,
            content_types: TYPES.iter().map(|kind| (*kind).into()).collect(),
        }),
    }
}

pub(super) fn viewer_artwork(viewer: &Viewer) -> Vec<BinaryAssetReference> {
    viewer
        .picture
        .iter()
        .filter(|url| !url.is_empty())
        .map(|url| BinaryAssetReference {
            key: key(format!("icon:{url}")),
            kind: Term {
                namespace: "dev.trakkin.artwork".into(),
                name: "icon".into(),
            },
        })
        .collect()
}

impl MyAnimeListAdapter {
    pub(super) async fn artwork(
        &self,
        owner: AssetOwner,
        asset: Key,
        maximum: u64,
    ) -> ControlResult<ReadAssetResult> {
        let invalid = || Failure::invalid("Invalid MyAnimeList artwork request");
        if asset.namespace != KEY_NAMESPACE || maximum == 0 {
            return Err(invalid());
        }
        let url = match owner {
            AssetOwner::Connection => {
                let session = self.session().await?;
                let url = asset.value.strip_prefix("icon:").ok_or_else(invalid)?;
                if session.viewer.picture.as_deref() != Some(url) {
                    return Err(invalid());
                }
                url
            }
            AssetOwner::Item { source, entity } if entity.namespace == "item" => {
                let (_, domain) = self.source(&source).await?;
                let id = item_id(&entity.value)?;
                asset
                    .value
                    .strip_prefix(&format!("{}:{id}:", domain.slug()))
                    .ok_or_else(invalid)?
            }
            _ => return Err(invalid()),
        };
        let url = Url::parse(url).map_err(|_| invalid())?;
        if url.scheme() != "https"
            || url.host_str() != Some("cdn.myanimelist.net")
            || url.port().is_some()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
            || !url.path().starts_with("/images/")
        {
            return Err(invalid());
        }
        let maximum = maximum.min(MAX_BYTES);
        let (content, content_type) = self.client.artwork(url, maximum).await?;
        let result = ReadAssetResult {
            content,
            content_type,
            cache_control: "private, max-age=86400".into(),
        };
        result
            .validate(maximum, TYPES)
            .map_err(|_| Error::InvalidResponse)?;
        Ok(result)
    }
}
