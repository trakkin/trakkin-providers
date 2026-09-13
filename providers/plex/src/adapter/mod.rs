mod configuration;
mod errors;
mod library;

use std::sync::Arc;

use tokio::sync::RwLock;
use trakkin_provider_sdk::control::{
    ControlResult, Failure, ProviderControl, async_trait, model::*,
};

use crate::{
    client::{PlexClient, PlexError},
    mapping,
    model::{LibrarySection, LibrarySections},
};
use configuration::PlexSettings;
use errors::{open_connection_failure, operation_failure, plex_failure};

#[derive(Clone)]
pub struct PlexAdapter {
    client_identifier: Arc<str>,
    client: Arc<RwLock<Option<PlexClient>>>,
}

impl PlexAdapter {
    pub fn new(process_instance_id: &str) -> Self {
        Self {
            client_identifier: format!("trakkin-{process_instance_id}").into(),
            client: Arc::new(RwLock::new(None)),
        }
    }

    async fn client(&self) -> ControlResult<PlexClient> {
        self.client.read().await.clone().ok_or_else(|| {
            operation_failure(
                FailureKind::Authentication,
                "connection_not_open",
                "The Plex connection is not open.",
            )
        })
    }

    async fn sections(client: &PlexClient) -> Result<Vec<LibrarySection>, PlexError> {
        let sections: LibrarySections = client.get_container("/library/sections").await?;
        Ok(sections.directories)
    }
}

#[async_trait]
impl ProviderControl for PlexAdapter {
    async fn describe_connection(&self) -> ControlResult<Vec<ConfigurationField>> {
        Ok(Self::configuration_fields())
    }

    async fn validate_connection(
        &self,
        configuration: ConnectionConfiguration,
    ) -> ControlResult<Vec<FieldProblem>> {
        Ok(
            PlexSettings::parse(&configuration.settings, &configuration.secrets)
                .err()
                .unwrap_or_default(),
        )
    }

    async fn open_connection(&self, configuration: ConnectionConfiguration) -> ControlResult<()> {
        let settings = PlexSettings::parse(&configuration.settings, &configuration.secrets)
            .map_err(|field_problems| Failure {
                field_problems,
                ..operation_failure(
                    FailureKind::InvalidInput,
                    "invalid_connection",
                    "The Plex connection settings are invalid.",
                )
            })?;
        let client = PlexClient::new(
            &settings.server_url,
            Some(settings.token),
            self.client_identifier.as_ref(),
        )
        .map_err(|error| open_connection_failure(&error))?;
        Self::sections(&client)
            .await
            .map_err(|error| open_connection_failure(&error))?;
        *self.client.write().await = Some(client);
        Ok(())
    }

    async fn discover_sources(&self) -> ControlResult<DiscoverSourcesResult> {
        let client = self.client().await?;
        let sections = Self::sections(&client).await.map_err(|error| {
            plex_failure(
                &error,
                "source_discovery_failed",
                "Plex libraries could not be discovered.",
            )
        })?;
        Ok(DiscoverSourcesResult {
            sources: sections
                .into_iter()
                .filter(|section| matches!(section.media_type.as_str(), "movie" | "show"))
                .map(|section| SourceSnapshot {
                    key: mapping::key(section.key),
                    display_name: section.title,
                })
                .collect(),
        })
    }
}
