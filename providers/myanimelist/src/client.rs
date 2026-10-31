mod http;

pub use http::Client;

use std::{sync::Arc, time::Duration};

use reqwest::RequestBuilder;
use serde::de::DeserializeOwned;
use trakkin_provider_sdk::control::model::ConnectionConfiguration;

use crate::model::{Domain, Media, Page, Viewer};

pub const ACCESS_TOKEN: &str = "access_token";

type Result<T> = std::result::Result<T, Error>;

#[derive(Debug)]
pub enum Error {
    InvalidEndpoint,
    InvalidCredentials,
    Unauthorized,
    Forbidden,
    NotFound,
    InvalidRequest,
    RateLimited(Duration),
    Transport,
    Unavailable,
    InvalidResponse,
}

pub struct Session {
    client: Arc<Client>,
    pub viewer: Viewer,
    access_token: String,
}

impl From<reqwest::Error> for Error {
    fn from(_: reqwest::Error) -> Self {
        Self::Transport
    }
}

impl Client {
    pub async fn viewer(&self, token: &str) -> Result<Viewer> {
        let request = self
            .http
            .get(format!("{}/v2/users/@me", self.api))
            .query(&[("fields", "id,name")])
            .bearer_auth(token);
        let viewer: Viewer = match self.json(request).await {
            Err(Error::NotFound) => return Err(Error::InvalidResponse),
            result => result?,
        };
        if viewer.id == 0 || viewer.name.trim().is_empty() {
            return Err(Error::InvalidResponse);
        }
        Ok(viewer)
    }
}

impl Session {
    pub async fn connect(client: Arc<Client>, config: ConnectionConfiguration) -> Result<Self> {
        let access_token = configured_token(&config)?;
        let viewer = client.viewer(&access_token).await?;
        Ok(Self {
            client,
            viewer,
            access_token,
        })
    }

    async fn read<T: DeserializeOwned>(&self, request: RequestBuilder) -> Result<T> {
        self.client
            .json(request.bearer_auth(&self.access_token))
            .await
    }

    pub async fn list(&self, domain: Domain, offset: u32, limit: u32) -> Result<Page> {
        let slug = domain.slug();
        self.read(
            self.client
                .http
                .get(format!("{}/v2/users/@me/{slug}list", self.client.api))
                .query(&[
                    ("fields", domain.fields("list_status")),
                    ("sort", format!("{slug}_title")),
                    ("nsfw", "true".into()),
                    ("offset", offset.to_string()),
                    ("limit", limit.to_string()),
                ]),
        )
        .await
    }

    pub async fn media(&self, domain: Domain, id: u32) -> Result<Option<Media>> {
        let request = self
            .client
            .http
            .get(format!("{}/v2/{}/{id}", self.client.api, domain.slug()))
            .query(&[("fields", domain.fields("my_list_status"))]);
        match self.read::<Media>(request).await {
            Ok(media) if media.id == id => Ok(Some(media)),
            Ok(_) => Err(Error::InvalidResponse),
            Err(Error::NotFound) => Ok(None),
            Err(error) => Err(error),
        }
    }
}

pub fn configured_token(config: &ConnectionConfiguration) -> Result<String> {
    match (
        config.settings.as_slice(),
        config.credentials.current().values.as_slice(),
    ) {
        ([], [secret]) if secret.key == ACCESS_TOKEN => String::from_utf8(secret.value.clone())
            .ok()
            .filter(|token| valid_token(token))
            .ok_or(Error::InvalidCredentials),
        _ => Err(Error::InvalidCredentials),
    }
}

fn valid_token(token: &str) -> bool {
    (1..=4096).contains(&token.len()) && token.bytes().all(|b| b.is_ascii_graphic())
}
