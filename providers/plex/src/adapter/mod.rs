mod configuration;
mod errors;
mod library;
mod write;

use std::{collections::HashMap, sync::Arc, time::Duration};

use reqwest::StatusCode;
use tokio::sync::RwLock;
use trakkin_provider_sdk::control::{
    ControlResult, Failure, ProviderControl, async_trait, model::*,
};

use crate::{
    client::{PlexClient, PlexError},
    mapping,
    model::{LibrarySection, LibrarySections, ServerInfo},
};
use configuration::PlexSettings;
use errors::{open_connection_failure, operation_failure, plex_failure};

#[derive(Clone)]
pub struct PlexAdapter {
    client_identifier: Arc<str>,
    connection: Arc<RwLock<Option<PlexConnection>>>,
}

enum SourceError {
    InvalidKey,
    Unknown,
    Native(PlexError),
}

#[derive(Clone)]
struct PlexConnection {
    client: PlexClient,
    server: ServerInfo,
    sections: Arc<RwLock<HashMap<String, LibrarySection>>>,
}

impl PlexAdapter {
    pub fn new(process_instance_id: &str) -> Self {
        Self {
            client_identifier: format!("trakkin-{process_instance_id}").into(),
            connection: Arc::new(RwLock::new(None)),
        }
    }

    async fn connection(&self) -> ControlResult<PlexConnection> {
        self.connection.read().await.clone().ok_or_else(|| {
            operation_failure(
                FailureKind::Authentication,
                "connection_not_open",
                "The Plex connection is not open.",
            )
        })
    }

    async fn load_sections(connection: &PlexConnection) -> Result<Vec<LibrarySection>, PlexError> {
        let sections = match connection
            .client
            .get_container::<LibrarySections>("/library/sections/all")
            .await
        {
            Ok(sections) => sections,
            Err(error) if error.status() == Some(StatusCode::NOT_FOUND) => {
                connection
                    .client
                    .get_container::<LibrarySections>("/library/sections")
                    .await?
            }
            Err(error) => return Err(error),
        };
        {
            let mut cache = connection.sections.write().await;
            *cache = sections
                .directories
                .iter()
                .cloned()
                .map(|section| (section.key.clone(), section))
                .collect();
        }
        Ok(sections.directories)
    }

    async fn resolve_source_section(
        connection: &PlexConnection,
        source_key: &Key,
    ) -> Result<LibrarySection, SourceError> {
        let section_key = mapping::parse_source_key(source_key).ok_or(SourceError::InvalidKey)?;
        if let Some(section) = connection.sections.read().await.get(section_key).cloned() {
            return Ok(section);
        }
        Self::load_sections(connection)
            .await
            .map_err(SourceError::Native)?
            .into_iter()
            .find(|section| section.key == section_key)
            .ok_or(SourceError::Unknown)
    }

    fn source_snapshot(connection: &PlexConnection, section: LibrarySection) -> SourceSnapshot {
        SourceSnapshot {
            key: mapping::source_key(&section.key),
            account_key: connection.account_key(),
            display_name: section.title,
            kind: mapping::term(mapping::MEDIA_NAMESPACE, section.media_type),
            availability: SourceAvailability::Available,
        }
    }
}

#[async_trait]
impl ProviderControl for PlexAdapter {
    const PROVIDER_ID: &'static str = "dev.trakkin.plex";
    const PROVIDER_VERSION: &'static str = env!("CARGO_PKG_VERSION");

    async fn describe_connection(&self) -> ControlResult<Vec<ConfigurationField>> {
        Ok(Self::configuration_fields())
    }

    async fn validate_connection(
        &self,
        configuration: ConnectionConfiguration,
    ) -> ControlResult<Vec<FieldProblem>> {
        Ok(PlexSettings::parse(
            &configuration.settings,
            &configuration.credentials.current().values,
        )
        .err()
        .unwrap_or_default())
    }

    async fn open_connection(
        &self,
        configuration: ConnectionConfiguration,
    ) -> ControlResult<OpenConnectionResult> {
        let settings = PlexSettings::parse(
            &configuration.settings,
            &configuration.credentials.current().values,
        )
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
        let server = client
            .get_container::<ServerInfo>("")
            .await
            .map_err(|error| open_connection_failure(&error))?;
        let display_name = if server.friendly_name.is_empty() {
            "Plex Media Server".to_owned()
        } else {
            server.friendly_name.clone()
        };
        let connection = PlexConnection {
            client,
            server,
            sections: Arc::new(RwLock::new(HashMap::new())),
        };
        let account = AccountSnapshot {
            key: connection.account_key(),
            display_name,
        };
        *self.connection.write().await = Some(connection);
        Ok(OpenConnectionResult {
            accounts: vec![account],
        })
    }

    async fn discover_sources(&self) -> ControlResult<DiscoverSourcesResult> {
        let connection = self.connection().await?;
        let sections = Self::load_sections(&connection).await.map_err(|error| {
            plex_failure(
                &error,
                "source_discovery_failed",
                "Plex libraries could not be discovered.",
            )
        })?;
        Ok(DiscoverSourcesResult {
            sources: sections
                .into_iter()
                .map(|section| Self::source_snapshot(&connection, section))
                .collect(),
        })
    }

    async fn shutdown(&self, _grace_period: Option<Duration>) {
        *self.connection.write().await = None;
    }
}

impl PlexConnection {
    fn account_key(&self) -> Key {
        mapping::account_key(&self.server.machine_identifier)
    }
}

fn next_page_offset(
    requested_offset: usize,
    response_offset: usize,
    returned: usize,
    total: Option<usize>,
) -> Option<usize> {
    if response_offset != requested_offset {
        return None;
    }
    let next = response_offset.checked_add(returned)?;
    if total.is_some_and(|total| next > total || (returned == 0 && requested_offset < total)) {
        return None;
    }
    Some(next)
}

fn catalog_paths(section: &LibrarySection) -> Vec<(String, Option<&'static str>)> {
    let path = format!("/library/sections/{}/all", section.key);
    match section.media_type.as_str() {
        "show" => ["2", "3", "4"]
            .into_iter()
            .map(|media_type| (path.clone(), Some(media_type)))
            .collect(),
        _ => vec![(path, None)],
    }
}
