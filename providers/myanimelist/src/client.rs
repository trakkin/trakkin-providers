mod http;

pub use http::Client;

use std::{sync::Arc, time::Duration};

use reqwest::{RequestBuilder, StatusCode};
use serde::{Deserialize, de::DeserializeOwned};
use tokio::sync::Mutex;
use trakkin_provider_sdk::control::model::{
    ConnectionConfiguration, Credentials, CredentialsError, Revision, SecretPatch, Secrets,
};
use trakkin_provider_sdk::http::bounded_body;

use crate::model::{Domain, ListStatus, Media, Page, Viewer};

pub const ACCESS_TOKEN: &str = "access_token";
pub const CLIENT_ID: &str = "c34a0d2a062fb81bbeec35594edbb23b";
const REFRESH_TOKEN: &str = "refresh_token";
const READ_BUDGET: Duration = Duration::from_millis(150);
const WRITE_BUDGET: Duration = Duration::from_secs(2);

type Result<T> = std::result::Result<T, Error>;

#[derive(Debug)]
pub enum Error {
    InvalidEndpoint,
    InvalidCredentials,
    Unauthorized,
    OAuthClientRejected,
    AuthorizationCodeRejected,
    RefreshTokenRejected,
    TokenRequestRejected,
    AccountChanged,
    Forbidden,
    NotFound,
    InvalidRequest,
    RateLimited(Duration),
    Deadline,
    Transport,
    Unavailable,
    ResponseTooLarge,
    InvalidResponse,
}

pub enum Save {
    Saved(ListStatus),
    CredentialsRenewed,
    Uncertain(Error),
}

#[derive(Deserialize)]
pub struct TokenPair {
    pub access_token: String,
    pub refresh_token: Option<String>,
}

#[derive(Deserialize)]
struct OAuthRejection {
    error: String,
}

pub struct Session {
    client: Arc<Client>,
    pub viewer: Viewer,
    credentials: Credentials,
    verified_revision: Mutex<Revision>,
}

impl From<reqwest::Error> for Error {
    fn from(_: reqwest::Error) -> Self {
        Self::Transport
    }
}

impl From<CredentialsError> for Error {
    fn from(_: CredentialsError) -> Self {
        Self::Unavailable
    }
}

impl TokenPair {
    pub fn configured(config: &ConnectionConfiguration) -> Result<(Revision, Self)> {
        if !config.settings.is_empty() {
            return Err(Error::InvalidCredentials);
        }
        Self::parse(config.credentials.current())
    }

    fn parse(secrets: Secrets) -> Result<(Revision, Self)> {
        let (mut access, mut refresh) = (None, None);
        for secret in secrets.values {
            let value = String::from_utf8(secret.value).map_err(|_| Error::InvalidCredentials)?;
            if !valid_token(&value) {
                return Err(Error::InvalidCredentials);
            }
            match secret.key.as_str() {
                ACCESS_TOKEN if access.is_none() => access = Some(value),
                REFRESH_TOKEN if refresh.is_none() => refresh = Some(value),
                _ => return Err(Error::InvalidCredentials),
            }
        }
        let tokens = Self {
            access_token: access.ok_or(Error::InvalidCredentials)?,
            refresh_token: refresh,
        };
        Ok((secrets.revision, tokens))
    }

    pub fn patches(self) -> Vec<SecretPatch> {
        let set = |key: &str, value: String| SecretPatch::Set {
            key: key.into(),
            value: value.into_bytes(),
        };
        let refresh = match self.refresh_token {
            Some(token) => set(REFRESH_TOKEN, token),
            None => SecretPatch::Remove {
                key: REFRESH_TOKEN.into(),
            },
        };
        vec![set(ACCESS_TOKEN, self.access_token), refresh]
    }
}

impl Client {
    pub async fn exchange(&self, code: &str, verifier: &str, redirect: &str) -> Result<TokenPair> {
        self.tokens(
            &[
                ("grant_type", "authorization_code"),
                ("client_id", CLIENT_ID),
                ("code_verifier", verifier),
                ("redirect_uri", redirect),
                ("code", code),
            ],
            Error::AuthorizationCodeRejected,
        )
        .await
    }

    async fn tokens(&self, form: &[(&str, &str)], invalid_grant: Error) -> Result<TokenPair> {
        let response = self
            .send(self.http.post(&self.oauth).form(form), READ_BUDGET)
            .await?;
        if matches!(
            response.status(),
            StatusCode::BAD_REQUEST | StatusCode::UNAUTHORIZED
        ) {
            let bytes = bounded_body(response, 16 * 1024, Error::ResponseTooLarge).await?;
            let reason = serde_json::from_slice::<OAuthRejection>(&bytes).ok();
            return Err(match reason.as_ref().map(|r| r.error.as_str()) {
                Some("invalid_client" | "unauthorized_client") => Error::OAuthClientRejected,
                Some("invalid_grant") => invalid_grant,
                _ => Error::TokenRequestRejected,
            });
        }
        let tokens: TokenPair = http::decode(response).await?;
        if !valid_token(&tokens.access_token)
            || !tokens.refresh_token.as_deref().is_some_and(valid_token)
        {
            return Err(Error::InvalidResponse);
        }
        Ok(tokens)
    }

    pub async fn viewer(&self, credentials: &TokenPair) -> Result<Viewer> {
        let request = self
            .http
            .get(format!("{}/v2/users/@me", self.api))
            .query(&[("fields", "id,name,picture")])
            .bearer_auth(&credentials.access_token);
        let viewer: Viewer = match self.json(request, READ_BUDGET).await {
            Err(Error::NotFound) => return Err(Error::InvalidResponse),
            result => result?,
        };
        if viewer.id == 0 || viewer.name.trim().is_empty() {
            return Err(Error::InvalidResponse);
        }
        Ok(viewer)
    }

    async fn renew(
        &self,
        credentials: &Credentials,
        expected: Option<u32>,
        rejected: Revision,
    ) -> Result<(Revision, Viewer)> {
        let mut verified = None;
        let current = credentials
            .refresh_with(rejected, |current| async {
                let (_, tokens) = TokenPair::parse(current)?;
                let (next, viewer) = self.refresh(&tokens).await?;
                if expected.is_some_and(|id| id != viewer.id) {
                    return Err(Error::AccountChanged);
                }
                verified = Some((next.access_token.clone(), viewer));
                Ok(next.patches())
            })
            .await?;
        let (revision, tokens) = TokenPair::parse(current)?;
        let viewer = match verified {
            Some((token, viewer)) if token == tokens.access_token => viewer,
            _ => self.viewer(&tokens).await?,
        };
        if expected.is_some_and(|id| id != viewer.id) {
            return Err(Error::AccountChanged);
        }
        Ok((revision, viewer))
    }

    async fn refresh(&self, credentials: &TokenPair) -> Result<(TokenPair, Viewer)> {
        let refresh_token = credentials
            .refresh_token
            .as_deref()
            .ok_or(Error::Unauthorized)?;
        let renewed = self
            .tokens(
                &[
                    ("grant_type", "refresh_token"),
                    ("client_id", CLIENT_ID),
                    ("refresh_token", refresh_token),
                ],
                Error::RefreshTokenRejected,
            )
            .await?;
        let viewer = self.viewer(&renewed).await?;
        Ok((renewed, viewer))
    }
}

impl Session {
    pub async fn connect(client: Arc<Client>, config: ConnectionConfiguration) -> Result<Self> {
        let (snapshot_revision, tokens) = TokenPair::configured(&config)?;
        let credentials = config.credentials;
        let (revision, viewer) = match client.viewer(&tokens).await {
            Ok(viewer) => (snapshot_revision, viewer),
            Err(Error::Unauthorized) => client.renew(&credentials, None, snapshot_revision).await?,
            Err(error) => return Err(error),
        };
        Ok(Self {
            client,
            viewer,
            credentials,
            verified_revision: Mutex::new(revision),
        })
    }

    async fn authorization(&self) -> Result<(Revision, TokenPair)> {
        let mut verified = self.verified_revision.lock().await;
        let (revision, tokens) = TokenPair::parse(self.credentials.current())?;
        if revision != *verified {
            if self.client.viewer(&tokens).await?.id != self.viewer.id {
                return Err(Error::AccountChanged);
            }
            *verified = revision;
        }
        Ok((revision, tokens))
    }

    async fn renew(&self, rejected: Revision) -> Result<()> {
        let mut verified = self.verified_revision.lock().await;
        if *verified == rejected {
            *verified = self
                .client
                .renew(&self.credentials, Some(self.viewer.id), rejected)
                .await?
                .0;
        }
        Ok(())
    }

    async fn read<T: DeserializeOwned>(&self, request: impl Fn() -> RequestBuilder) -> Result<T> {
        let send = |auth: TokenPair| {
            self.client
                .json(request().bearer_auth(auth.access_token), READ_BUDGET)
        };
        let (revision, auth) = self.authorization().await?;
        match send(auth).await {
            Err(Error::Unauthorized) => {
                self.renew(revision).await?;
                send(self.authorization().await?.1).await
            }
            result => result,
        }
    }

    pub async fn list(&self, domain: Domain, offset: u32, limit: u32) -> Result<Page> {
        let slug = domain.slug();
        self.read(|| {
            self.client
                .http
                .get(format!("{}/v2/users/@me/{slug}list", self.client.api))
                .query(&[
                    ("fields", domain.fields("list_status")),
                    ("sort", format!("{slug}_title")),
                    ("nsfw", "true".into()),
                    ("offset", offset.to_string()),
                    ("limit", limit.to_string()),
                ])
        })
        .await
    }

    fn url(&self, domain: Domain, id: u32) -> String {
        format!("{}/v2/{}/{id}", self.client.api, domain.slug())
    }

    pub async fn media(&self, domain: Domain, id: u32) -> Result<Option<Media>> {
        let get = || {
            self.client
                .http
                .get(self.url(domain, id))
                .query(&[("fields", domain.fields("my_list_status"))])
        };
        match self.read::<Media>(get).await {
            Ok(media) if media.id == id => Ok(Some(media)),
            Ok(_) => Err(Error::InvalidResponse),
            Err(Error::NotFound) => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub async fn remove_entry(&self, domain: Domain, id: u32) -> Result<()> {
        let (_, auth) = self.authorization().await?;
        let request = self
            .client
            .http
            .delete(format!("{}/my_list_status", self.url(domain, id)))
            .bearer_auth(auth.access_token);
        let response = self.client.send(request, WRITE_BUDGET).await?;
        if !response.status().is_success() {
            return Err(Error::InvalidResponse);
        }
        Ok(())
    }

    pub async fn save(&self, domain: Domain, id: u32, fields: &[(&str, String)]) -> Result<Save> {
        let (revision, auth) = self.authorization().await?;
        let request = self
            .client
            .http
            .put(format!("{}/my_list_status", self.url(domain, id)))
            .form(fields)
            .bearer_auth(auth.access_token);
        match self.client.json(request, WRITE_BUDGET).await {
            Ok(entry) => Ok(Save::Saved(entry)),
            Err(Error::Unauthorized) => {
                self.renew(revision).await?;
                Ok(Save::CredentialsRenewed)
            }
            Err(
                error @ (Error::Transport
                | Error::Unavailable
                | Error::ResponseTooLarge
                | Error::InvalidResponse),
            ) => Ok(Save::Uncertain(error)),
            Err(error) => Err(error),
        }
    }
}

pub fn valid_token(token: &str) -> bool {
    (1..=4096).contains(&token.len()) && token.bytes().all(|b| b.is_ascii_graphic())
}
