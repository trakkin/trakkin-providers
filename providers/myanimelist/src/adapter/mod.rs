mod errors;
mod library;

use std::{sync::Arc, time::Duration};

use tokio::sync::RwLock;
use trakkin_provider_sdk::{
    common::Failure,
    control::{ControlResult, ProviderControl, async_trait, model::*},
};

use crate::{
    client::{ACCESS_TOKEN, Client, Session, configured_token},
    mapping::key,
    model::{Domain, Viewer},
};

#[derive(Clone)]
pub struct MyAnimeListAdapter {
    client: Arc<Client>,
    session: Arc<RwLock<Option<Arc<Session>>>>,
}

impl MyAnimeListAdapter {
    pub fn new() -> ControlResult<Self> {
        Ok(Self::from_client(Client::new()?))
    }

    pub fn with_endpoint(endpoint: &str) -> ControlResult<Self> {
        Ok(Self::from_client(Client::with_endpoint(endpoint)?))
    }

    fn from_client(client: Client) -> Self {
        Self {
            client: Arc::new(client),
            session: Default::default(),
        }
    }

    async fn session(&self) -> ControlResult<Arc<Session>> {
        self.session.read().await.clone().ok_or_else(|| {
            Failure::coded(
                FailureKind::Authentication,
                "connection_not_open",
                "MyAnimeList connection is not open",
            )
        })
    }

    async fn source(&self, source: &Key) -> ControlResult<(Arc<Session>, Domain)> {
        let session = self.session().await?;
        let domain = Domain::ALL
            .into_iter()
            .find(|&domain| library_key(domain, session.viewer.id) == *source)
            .ok_or_else(|| Failure::new(FailureKind::Permission, "Unknown MyAnimeList source"))?;
        Ok((session, domain))
    }
}

fn library_key(domain: Domain, viewer: u32) -> Key {
    key(format!("{}:{viewer}", domain.slug()))
}

fn account(viewer: &Viewer) -> AccountSnapshot {
    AccountSnapshot {
        key: key(format!("account:{}", viewer.id)),
        display_name: viewer.name.clone(),
    }
}

#[async_trait]
impl ProviderControl for MyAnimeListAdapter {
    const PROVIDER_ID: &'static str = "dev.trakkin.myanimelist";
    const PROVIDER_VERSION: &'static str = env!("CARGO_PKG_VERSION");

    async fn describe_connection(&self) -> ControlResult<Vec<ConfigurationField>> {
        Ok(vec![ConfigurationField {
            required: true,
            secret: true,
            ..ConfigurationField::new(
                ACCESS_TOKEN,
                "MyAnimeList access token",
                ConfigurationValueKind::Text,
            )
        }])
    }

    async fn validate_connection(
        &self,
        config: ConnectionConfiguration,
    ) -> ControlResult<Vec<FieldProblem>> {
        Ok(if configured_token(&config).is_ok() {
            Vec::new()
        } else {
            vec![FieldProblem {
                path: ACCESS_TOKEN.into(),
                code: "required".into(),
                message: "A valid MyAnimeList access token is required".into(),
            }]
        })
    }

    async fn open_connection(
        &self,
        config: ConnectionConfiguration,
    ) -> ControlResult<OpenConnectionResult> {
        let session = Session::connect(self.client.clone(), config).await?;
        let result = OpenConnectionResult {
            accounts: vec![account(&session.viewer)],
        };
        *self.session.write().await = Some(Arc::new(session));
        Ok(result)
    }

    async fn discover_sources(&self) -> ControlResult<DiscoverSourcesResult> {
        let session = self.session().await?;
        Ok(DiscoverSourcesResult {
            sources: Domain::ALL
                .into_iter()
                .map(|domain| SourceSnapshot {
                    key: library_key(domain, session.viewer.id),
                    account_key: account(&session.viewer).key,
                    display_name: domain.label().into(),
                    kind: Term {
                        namespace: "dev.trakkin.source".into(),
                        name: domain.slug().into(),
                    },
                    availability: SourceAvailability::Available,
                })
                .collect(),
        })
    }

    async fn shutdown(&self, _grace_period: Option<Duration>) {
        *self.session.write().await = None;
    }
}
