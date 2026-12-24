use reqwest::Url;
use trakkin_provider_sdk::{
    common::Failure,
    control::{ControlResult, model::*},
};

use super::MyAnimeListAdapter;
use crate::model::Viewer;

impl MyAnimeListAdapter {
    pub(super) async fn image(
        &self,
        image: ImageReference,
        maximum_bytes: u64,
    ) -> ControlResult<Image> {
        let invalid = || Failure::invalid("Invalid MyAnimeList image request");
        let url = match image {
            ImageReference::ConnectionIcon(url)
                if connection_icon(&self.session().await?.viewer).as_ref() == Some(&url) =>
            {
                url
            }
            ImageReference::ItemArtwork { source, key, .. } => {
                self.source(&source).await?;
                key
            }
            _ => return Err(invalid()),
        };
        let url = Url::parse(&url).map_err(|_| invalid())?;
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
        let (content, content_type) = self.client.image(url, maximum_bytes).await?;
        Ok(Image {
            content,
            content_type,
        })
    }
}

pub(super) fn connection_icon(viewer: &Viewer) -> Option<String> {
    viewer.picture.clone().filter(|url| !url.is_empty())
}
