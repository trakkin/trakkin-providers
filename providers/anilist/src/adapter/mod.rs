mod assets;
mod errors;
mod history;
mod library;
mod write;

use std::{
    collections::BTreeMap,
    sync::Arc,
    time::{Duration, Instant},
};

use tokio::sync::{Mutex, RwLock};
use trakkin_provider_sdk::control::{ControlResult, ProviderControl, async_trait, model::*};

use crate::{
    client::{AniListClient, ENDPOINT},
    mapping::{self, MediaDomain},
    model::Viewer,
};
use assets::{source_asset_capabilities, viewer_artwork};
use errors::{native_failure, operation_failure};

const ACCESS_TOKEN: &str = "access_token";

#[derive(Clone)]
pub struct AniListAdapter {
    endpoint: Arc<str>,
    session: Arc<RwLock<Option<Session>>>,
    authentications: Arc<Mutex<BTreeMap<String, Instant>>>,
}

#[derive(Clone)]
struct Session {
    client: AniListClient,
    viewer: Viewer,
}

impl Default for AniListAdapter {
    fn default() -> Self {
        Self::with_endpoint(ENDPOINT)
    }
}

impl AniListAdapter {
    pub fn with_endpoint(endpoint: impl Into<Arc<str>>) -> Self {
        Self {
            endpoint: endpoint.into(),
            session: Default::default(),
            authentications: Default::default(),
        }
    }

    async fn session(&self) -> ControlResult<Session> {
        self.session.read().await.clone().ok_or_else(|| {
            operation_failure(
                FailureKind::Authentication,
                "connection_not_open",
                "AniList connection is not open",
            )
        })
    }
}

#[async_trait]
impl ProviderControl for AniListAdapter {
    const PROVIDER_ID: &'static str = "dev.trakkin.anilist";
    const PROVIDER_VERSION: &'static str = env!("CARGO_PKG_VERSION");

    async fn validate_connection(
        &self,
        configuration: ConnectionConfiguration,
    ) -> ControlResult<Vec<FieldProblem>> {
        let valid = configured_token(&configuration)
            .is_some_and(|token| AniListClient::with_endpoint(&token, &self.endpoint).is_ok());
        Ok(if valid {
            Vec::new()
        } else {
            vec![FieldProblem {
                path: ACCESS_TOKEN.into(),
                code: "required".into(),
                message: "A valid AniList access token is required".into(),
            }]
        })
    }

    async fn list_authentication_methods(&self) -> ControlResult<Vec<AuthenticationMethod>> {
        Ok(vec![AuthenticationMethod {
            key: "token".into(),
            display_name: "Sign in with AniList".into(),
            fields: Vec::new(),
            interactions: Vec::new(),
        }])
    }

    async fn start_authentication(
        &self,
        request: StartAuthenticationRequest,
    ) -> ControlResult<AuthenticationProgress> {
        if request.method != "token" {
            return Err(operation_failure(
                FailureKind::Unsupported,
                "authentication_method_unknown",
                "authentication method is unsupported",
            ));
        }
        let mut pending = self.authentications.lock().await;
        pending.retain(|_, deadline| *deadline > Instant::now());
        if pending.len() >= 8 {
            return Err(operation_failure(
                FailureKind::Conflict,
                "authentication_limit",
                "too many pending authentications",
            ));
        }
        let authentication_id = uuid::Uuid::new_v4().to_string();
        pending.insert(
            authentication_id.clone(),
            Instant::now() + Duration::from_secs(300),
        );
        Ok(AuthenticationProgress {
            authentication_id,
            state: AuthenticationState::InputRequired {
                prompt: AuthenticationPrompt {
                    message: "Authorize Trakkin on AniList, then paste the access token here.".into(),
                    verification_url: "https://anilist.co/api/v2/oauth/authorize?client_id=46146&response_type=token".into(),
                    fields: vec![token_field()],
                    ..Default::default()
                },
                retry_after: None,
            },
        })
    }

    async fn continue_authentication(
        &self,
        request: ContinueAuthenticationRequest,
    ) -> ControlResult<AuthenticationProgress> {
        let deadline = self
            .authentications
            .lock()
            .await
            .get(&request.authentication_id)
            .copied()
            .ok_or_else(|| {
                operation_failure(
                    FailureKind::InvalidInput,
                    "authentication_not_found",
                    "authentication is unknown",
                )
            })?;
        if deadline <= Instant::now() {
            return Err(operation_failure(
                FailureKind::InvalidInput,
                "authentication_expired",
                "authentication expired",
            ));
        }
        let token = request
            .values
            .iter()
            .find(|value| value.key == ACCESS_TOKEN)
            .and_then(|value| match &value.value {
                ScalarValue::Text(token) => Some(token),
                _ => None,
            })
            .ok_or_else(|| {
                operation_failure(
                    FailureKind::InvalidInput,
                    "access_token_required",
                    "access token is required",
                )
            })?;
        let client = AniListClient::with_endpoint(token, &self.endpoint).map_err(|_| {
            operation_failure(
                FailureKind::InvalidInput,
                "invalid_access_token",
                "access token is invalid",
            )
        })?;
        let viewer = client.viewer().await.map_err(native_failure)?;
        let pending = self
            .authentications
            .lock()
            .await
            .remove(&request.authentication_id);
        let state = match pending {
            Some(deadline) if deadline > Instant::now() => {
                request
                    .credentials
                    .update(vec![SecretPatch::Set {
                        key: ACCESS_TOKEN.into(),
                        value: token.as_bytes().to_vec(),
                    }])
                    .await?;
                AuthenticationState::Completed {
                    accounts: vec![account(&viewer)],
                }
            }
            Some(_) => AuthenticationState::Expired,
            None => AuthenticationState::Cancelled,
        };
        Ok(AuthenticationProgress {
            authentication_id: request.authentication_id,
            state,
        })
    }

    async fn cancel_authentication(
        &self,
        CancelAuthenticationRequest {
            authentication_id, ..
        }: CancelAuthenticationRequest,
    ) -> ControlResult<()> {
        self.authentications.lock().await.remove(&authentication_id);
        Ok(())
    }

    async fn open_connection(
        &self,
        configuration: ConnectionConfiguration,
    ) -> ControlResult<OpenConnectionResult> {
        let token = configured_token(&configuration).ok_or_else(|| {
            operation_failure(
                FailureKind::InvalidInput,
                "invalid_configuration",
                "only an access token is accepted",
            )
        })?;
        let invalid_token = || {
            operation_failure(
                FailureKind::InvalidInput,
                "invalid_access_token",
                "access token is invalid",
            )
        };
        let token = token.as_str();
        let client =
            AniListClient::with_endpoint(token, &self.endpoint).map_err(|_| invalid_token())?;
        let viewer = client.viewer().await.map_err(native_failure)?;
        let accounts = vec![account(&viewer)];
        let artwork = viewer_artwork(&viewer);
        *self.session.write().await = Some(Session { client, viewer });
        Ok(OpenConnectionResult { artwork, accounts })
    }

    async fn discover_sources(&self) -> ControlResult<DiscoverSourcesResult> {
        let session = self.session().await?;
        Ok(DiscoverSourcesResult {
            sources: MediaDomain::ALL
                .into_iter()
                .map(|domain| SourceSnapshot {
                    artwork: Vec::new(),
                    key: library_key(domain, session.viewer.id),
                    account_key: account(&session.viewer).key,
                    display_name: domain.display_name().into(),
                    kind: Term {
                        namespace: "dev.trakkin.source".into(),
                        name: domain.slug().into(),
                    },
                    availability: SourceAvailability::Available,
                    capabilities: source_asset_capabilities(),
                })
                .collect(),
        })
    }

    async fn read_asset(&self, request: ReadAssetRequest) -> ControlResult<ReadAssetResult> {
        self.read_asset_content(request.owner, request.asset_key, request.maximum_bytes)
            .await
    }

    async fn shutdown(&self, _grace_period: Option<Duration>) {
        self.authentications.lock().await.clear();
        *self.session.write().await = None;
    }
}

fn library_key(domain: MediaDomain, viewer: u32) -> Key {
    mapping::key(format!("{}:{viewer}", domain.slug()))
}

fn library_domain(source: &Key, viewer: u32) -> Option<MediaDomain> {
    MediaDomain::ALL
        .into_iter()
        .find(|&domain| library_key(domain, viewer) == *source)
}

fn account(viewer: &Viewer) -> AccountSnapshot {
    AccountSnapshot {
        key: mapping::key(format!("account:{}", viewer.id)),
        display_name: viewer.name.clone(),
    }
}

fn configured_token(configuration: &ConnectionConfiguration) -> Option<String> {
    match (
        configuration.settings.as_slice(),
        configuration.credentials.current().values.as_slice(),
    ) {
        ([], [secret]) if secret.key == ACCESS_TOKEN => {
            String::from_utf8(secret.value.clone()).ok()
        }
        _ => None,
    }
}

fn token_field() -> ConfigurationField {
    ConfigurationField {
        required: true,
        secret: true,
        ..ConfigurationField::new(
            ACCESS_TOKEN,
            "AniList access token",
            ConfigurationValueKind::Text,
        )
    }
}
