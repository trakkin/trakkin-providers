mod errors;
mod library;

use std::sync::Arc;

use tokio::sync::RwLock;
use trakkin_provider_sdk::control::{ControlResult, ProviderControl, async_trait, model::*};

use crate::{
    client::{AniListClient, ENDPOINT},
    mapping,
};
use errors::{native_failure, operation_failure};

const ACCESS_TOKEN: &str = "access_token";
const ANIME: &str = "anime";

#[derive(Clone)]
pub struct AniListAdapter {
    endpoint: Arc<str>,
    session: Arc<RwLock<Option<Session>>>,
}

#[derive(Clone)]
struct Session {
    client: AniListClient,
    user_id: u32,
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
    async fn describe_connection(&self) -> ControlResult<Vec<ConfigurationField>> {
        Ok(vec![ConfigurationField {
            required: true,
            secret: true,
            ..ConfigurationField::new(
                ACCESS_TOKEN,
                "AniList access token",
                ConfigurationValueKind::Text,
            )
        }])
    }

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

    async fn open_connection(&self, configuration: ConnectionConfiguration) -> ControlResult<()> {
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
        let user_id = client.viewer_id().await.map_err(native_failure)?;
        *self.session.write().await = Some(Session { client, user_id });
        Ok(())
    }

    async fn discover_sources(&self) -> ControlResult<DiscoverSourcesResult> {
        Ok(DiscoverSourcesResult {
            sources: vec![SourceSnapshot {
                key: mapping::key(ANIME),
                display_name: "Anime".into(),
            }],
        })
    }
}

fn configured_token(configuration: &ConnectionConfiguration) -> Option<String> {
    match (
        configuration.settings.as_slice(),
        configuration.secrets.as_slice(),
    ) {
        ([], [secret]) if secret.key == ACCESS_TOKEN => {
            String::from_utf8(secret.value.clone()).ok()
        }
        _ => None,
    }
}
