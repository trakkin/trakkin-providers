use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use reqwest::Url;
use tokio::sync::Mutex;
use trakkin_provider_sdk::{
    common::Failure,
    control::{ControlResult, model::*},
};
use uuid::Uuid;

use super::{MyAnimeListAdapter, account};
use crate::client::{ACCESS_TOKEN, CLIENT_ID, TokenPair, valid_token};

const AUTH_LIFETIME: Duration = Duration::from_secs(300);
const MAX_PENDING: usize = 8;
const REDIRECT_URI: &str = "http://localhost";

pub(super) struct Pending {
    challenge: Arc<Mutex<Challenge>>,
    deadline: Instant,
}

struct Challenge {
    verifier: String,
    state: String,
}

fn secret_field(key: &str, name: &str) -> ConfigurationField {
    ConfigurationField {
        required: true,
        secret: true,
        ..ConfigurationField::new(key, name, ConfigurationValueKind::Text)
    }
}

pub(super) fn methods() -> Vec<AuthenticationMethod> {
    vec![
        AuthenticationMethod {
            key: "oauth".into(),
            display_name: "Sign in with MyAnimeList".into(),
            fields: Vec::new(),
            interactions: Vec::new(),
        },
        AuthenticationMethod {
            key: "token".into(),
            display_name: "Use an existing access token".into(),
            fields: vec![secret_field(ACCESS_TOKEN, "MyAnimeList access token")],
            interactions: Vec::new(),
        },
    ]
}

fn input<'a>(values: &'a [ConfigurationValue], key: &str) -> ControlResult<&'a str> {
    match values {
        [
            ConfigurationValue {
                key: name,
                value: ScalarValue::Text(text),
            },
        ] if name == key => Ok(text.trim()),
        _ => Err(Failure::invalid("Invalid MyAnimeList authentication input")),
    }
}

impl MyAnimeListAdapter {
    pub(super) async fn start(
        &self,
        request: StartAuthenticationRequest,
    ) -> ControlResult<AuthenticationProgress> {
        let authentication_id = Uuid::new_v4().to_string();
        let state = match request.method.as_str() {
            "token" => {
                let token = input(&request.values, ACCESS_TOKEN)?;
                if !valid_token(token) {
                    return Err(Failure::invalid("Invalid MyAnimeList access token"));
                }
                let tokens = TokenPair {
                    access_token: token.into(),
                    refresh_token: None,
                };
                let viewer = self.client.viewer(&tokens).await?;
                request.credentials.update(tokens.patches()).await?;
                AuthenticationState::Completed {
                    accounts: vec![account(&viewer)],
                }
            }
            "oauth" if request.values.is_empty() => self.begin_oauth(&authentication_id).await?,
            "oauth" => {
                return Err(Failure::invalid(
                    "MyAnimeList sign-in takes no configuration",
                ));
            }
            _ => return Err(Failure::unsupported()),
        };
        Ok(AuthenticationProgress {
            authentication_id,
            state,
        })
    }

    async fn begin_oauth(&self, id: &str) -> ControlResult<AuthenticationState> {
        let mut pending = self.pending.lock().await;
        let now = Instant::now();
        pending.retain(|_, auth| auth.deadline > now);
        if pending.len() >= MAX_PENDING {
            return Err(Failure::new(
                FailureKind::Conflict,
                "Too many pending authentications",
            ));
        }
        let challenge = Challenge {
            verifier: format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple()),
            state: Uuid::new_v4().to_string(),
        };
        let prompt = challenge.prompt();
        pending.insert(
            id.into(),
            Pending {
                challenge: Arc::new(Mutex::new(challenge)),
                deadline: now + AUTH_LIFETIME,
            },
        );
        Ok(AuthenticationState::InputRequired {
            prompt,
            retry_after: None,
        })
    }

    pub(super) async fn finish(
        &self,
        request: ContinueAuthenticationRequest,
    ) -> ControlResult<AuthenticationProgress> {
        let authentication_id = request.authentication_id;
        let challenge = {
            let mut pending = self.pending.lock().await;
            let auth = pending
                .get(&authentication_id)
                .ok_or_else(|| Failure::invalid("Unknown authentication"))?;
            if auth.deadline <= Instant::now() {
                pending.remove(&authentication_id);
                return Ok(AuthenticationProgress {
                    authentication_id,
                    state: AuthenticationState::Expired,
                });
            }
            auth.challenge.clone().try_lock_owned().map_err(|_| {
                Failure::new(
                    FailureKind::Conflict,
                    "MyAnimeList authorization is already in progress",
                )
            })?
        };
        let redirect = input(&request.values, "redirect_url")?;
        let code = challenge.code(redirect)?;
        let credentials = self
            .client
            .exchange(&code, &challenge.verifier, REDIRECT_URI)
            .await?;
        let viewer = self.client.viewer(&credentials).await?;
        let pending = self.pending.lock().await.remove(&authentication_id);
        let state = match pending {
            None => AuthenticationState::Cancelled,
            Some(auth) if auth.deadline <= Instant::now() => AuthenticationState::Expired,
            Some(_) => {
                request.credentials.update(credentials.patches()).await?;
                AuthenticationState::Completed {
                    accounts: vec![account(&viewer)],
                }
            }
        };
        Ok(AuthenticationProgress {
            authentication_id,
            state,
        })
    }
}

impl Challenge {
    fn prompt(&self) -> AuthenticationPrompt {
        let url = Url::parse_with_params(
            "https://myanimelist.net/v1/oauth2/authorize",
            [
                ("response_type", "code"),
                ("client_id", CLIENT_ID),
                ("redirect_uri", REDIRECT_URI),
                ("state", &self.state),
                ("code_challenge", &self.verifier),
                ("code_challenge_method", "plain"),
            ],
        )
        .expect("fixed authorization URL");
        AuthenticationPrompt {
            message: "After you authorize Trakkin on MyAnimeList, copy the full localhost URL from your browser's address bar. \
                      Paste it here even if the page didn't load."
                .into(),
            verification_url: url.into(),
            fields: vec![secret_field("redirect_url", "Redirect URL")],
            ..Default::default()
        }
    }

    fn code(&self, input: &str) -> ControlResult<String> {
        let invalid = || Failure::invalid("Invalid MyAnimeList redirect URL or state");
        let mut url = Url::parse(input).map_err(|_| invalid())?;
        let mut code = None;
        let mut verified = false;
        for (key, value) in url.query_pairs() {
            match key.as_ref() {
                "state" if !verified && value == self.state => verified = true,
                "code" if code.is_none() && valid_token(&value) => code = Some(value.into_owned()),
                _ => return Err(invalid()),
            }
        }
        url.set_query(None);
        if !verified || url.as_str() != format!("{REDIRECT_URI}/") {
            return Err(invalid());
        }
        code.ok_or_else(invalid)
    }
}
