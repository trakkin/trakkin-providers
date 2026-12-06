mod accounts;
mod assets;
mod authentication;
mod community;
mod configuration;
mod episode_address;
mod errors;
mod history;
mod library;
mod signals;
mod write;

use std::{collections::HashMap, sync::Arc, time::Duration};

use reqwest::StatusCode;
use tokio::sync::{Mutex, RwLock};
use trakkin_provider_sdk::control::{
    ControlResult, Failure, ProviderControl, async_trait, model::*,
};

use crate::{
    client::{PlexClient, PlexError},
    mapping,
    model::{LibrarySection, LibrarySections, ServerInfo},
};
use assets::{connection_icon, section_artwork, source_asset_capabilities};
use authentication::PendingAuthentication;
use configuration::{PlexSettings, field_problem};
use errors::{open_connection_failure, operation_failure, plex_failure};

#[derive(Clone)]
pub struct PlexAdapter {
    client_identifier: Arc<str>,
    cloud_base_url: Arc<str>,
    connection: Arc<RwLock<Option<PlexConnection>>>,
    configuration: Arc<RwLock<Vec<ConfigurationField>>>,
    authentications: Arc<Mutex<HashMap<String, Arc<PendingAuthentication>>>>,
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
    user_id: Option<u64>,
    webhook_account: Option<u64>,
    community: Option<community::Community>,
    sections: Arc<RwLock<HashMap<String, LibrarySection>>>,
}

impl PlexAdapter {
    pub fn new(process_instance_id: &str) -> Self {
        Self::with_cloud_base_url(process_instance_id, "https://plex.tv")
    }

    pub fn with_cloud_base_url(
        process_instance_id: &str,
        cloud_base_url: impl Into<Arc<str>>,
    ) -> Self {
        Self {
            client_identifier: format!("trakkin-{process_instance_id}").into(),
            cloud_base_url: cloud_base_url.into(),
            connection: Arc::new(RwLock::new(None)),
            configuration: Arc::new(RwLock::new(Self::configuration_fields())),
            authentications: Arc::new(Mutex::new(HashMap::new())),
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

    async fn open_server(
        &self,
        settings: &PlexSettings,
    ) -> ControlResult<(accounts::ResolvedUser, Vec<SecretPatch>)> {
        let client_identifier = settings
            .client_identifier
            .as_deref()
            .unwrap_or(&self.client_identifier);
        let client_identifier_patch = settings
            .client_identifier
            .is_none()
            .then(|| set_secret("client_identifier", client_identifier.as_bytes().to_vec()));
        let mut patches: Vec<_> = client_identifier_patch.into_iter().collect();
        if settings.account_token.is_some() {
            let resolved = self.resolve_user(settings).await?;
            if settings.token.is_some() {
                patches.push(SecretPatch::Remove {
                    key: "token".into(),
                });
            }
            return Ok((resolved, patches));
        }
        if settings.user_id.is_some() {
            return Err(operation_failure(
                FailureKind::Permission,
                "plex_sign_in_required",
                "Sign in with Plex before selecting a server user.",
            ));
        }
        let token = settings.token.clone().ok_or_else(|| {
            operation_failure(
                FailureKind::Authentication,
                "connection_authentication_failed",
                "Sign in with Plex to connect to this server.",
            )
        })?;
        let client = PlexClient::new(&settings.server_url, Some(token), client_identifier)
            .map_err(|error| open_connection_failure(&error))?;
        let server = client
            .get_container::<ServerInfo>("")
            .await
            .map_err(|error| open_connection_failure(&error))?;
        let user = accounts::ServerAccount {
            id: 0,
            name: server.friendly_name.clone(),
        };
        Ok((
            accounts::ResolvedUser {
                client,
                server,
                user,
                fields: Self::configuration_fields(),
                webhook_account: None,
                community: None,
            },
            patches,
        ))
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
            artwork: section_artwork(&section)
                .into_iter()
                .map(|(asset, _)| asset)
                .collect(),
            key: mapping::source_key(&section.key),
            account_key: connection.account_key(),
            display_name: section.title,
            kind: mapping::term(mapping::MEDIA_NAMESPACE, section.media_type),
            availability: SourceAvailability::Available,
            capabilities: source_asset_capabilities(),
        }
    }
}

#[async_trait]
impl ProviderControl for PlexAdapter {
    const PROVIDER_ID: &'static str = "dev.trakkin.plex";
    const PROVIDER_VERSION: &'static str = env!("CARGO_PKG_VERSION");

    async fn describe_connection(&self) -> ControlResult<Vec<ConfigurationField>> {
        Ok(self.configuration.read().await.clone())
    }

    async fn validate_connection(
        &self,
        configuration: ConnectionConfiguration,
    ) -> ControlResult<Vec<FieldProblem>> {
        *self.configuration.write().await = Self::configuration_fields();
        let field_problems = match PlexSettings::parse(
            &configuration.settings,
            &configuration.credentials.current().values,
        ) {
            Ok(settings) if settings.account_token.is_some() => {
                match self.server_users(&settings).await {
                    Ok(directory) => {
                        let selected = directory.select(settings.user_id);
                        *self.configuration.write().await =
                            directory.fields(selected.as_ref().ok().map(|user| user.id));
                        selected
                            .err()
                            .map(|error| field_problem("user_id", &error.code, &error.message))
                            .into_iter()
                            .collect()
                    }
                    Err(error) => vec![field_problem("user_id", &error.code, &error.message)],
                }
            }
            Ok(_) => Vec::new(),
            Err(problems) => problems
                .into_iter()
                .filter(|problem| problem.path != "token" || problem.code != "required")
                .collect(),
        };
        Ok(field_problems)
    }

    async fn list_authentication_methods(&self) -> ControlResult<Vec<AuthenticationMethod>> {
        Ok(vec![AuthenticationMethod {
            key: authentication::PIN_METHOD.to_owned(),
            display_name: "Sign in with Plex".to_owned(),
            interactions: Vec::new(),
            fields: Vec::new(),
        }])
    }

    async fn start_authentication(
        &self,
        request: StartAuthenticationRequest,
    ) -> ControlResult<AuthenticationProgress> {
        self.start_pin(request).await
    }

    async fn continue_authentication(
        &self,
        request: ContinueAuthenticationRequest,
    ) -> ControlResult<AuthenticationProgress> {
        self.continue_pin(request.authentication_id, request.credentials)
            .await
    }

    async fn cancel_authentication(
        &self,
        CancelAuthenticationRequest {
            authentication_id, ..
        }: CancelAuthenticationRequest,
    ) -> ControlResult<()> {
        self.cancel_pin(&authentication_id).await
    }

    async fn open_connection(
        &self,
        configuration: ConnectionConfiguration,
    ) -> ControlResult<OpenConnectionResult> {
        let credentials = configuration.credentials.current();
        let settings = PlexSettings::parse(&configuration.settings, &credentials.values).map_err(
            |field_problems| {
                tracing::warn!(
                    problem_count = field_problems.len(),
                    event.name = "connection_failed",
                    "Plex connection settings were rejected"
                );
                Failure {
                    field_problems,
                    ..operation_failure(
                        FailureKind::InvalidInput,
                        "invalid_connection",
                        "The Plex connection settings are invalid.",
                    )
                }
            },
        )?;
        let (resolved, patches) = self.open_server(&settings).await.inspect_err(|failure| {
            tracing::warn!(
                failure.code = %failure.code,
                failure.category = ?failure.kind,
                event.name = "connection_failed", "Plex connection could not be opened"
            );
        })?;
        if !patches.is_empty() {
            configuration
                .credentials
                .update_if_current(credentials.revision, patches)
                .await?;
        }
        let display_name = if resolved.user.name.is_empty() {
            "Plex Media Server".to_owned()
        } else {
            resolved.user.name.clone()
        };
        let connection = PlexConnection {
            client: resolved.client,
            server: resolved.server,
            user_id: (resolved.user.id != 0).then_some(resolved.user.id),
            webhook_account: resolved.webhook_account,
            community: resolved.community,
            sections: Arc::new(RwLock::new(HashMap::new())),
        };
        *self.configuration.write().await = resolved.fields;
        let account = AccountSnapshot {
            key: connection.account_key(),
            display_name,
        };
        *self.connection.write().await = Some(connection);
        tracing::info!(
            account_count = 1,
            event.name = "connection_opened",
            "Plex connection opened"
        );
        Ok(OpenConnectionResult {
            artwork: vec![connection_icon()],
            accounts: vec![account],
        })
    }

    async fn discover_sources(&self) -> ControlResult<DiscoverSourcesResult> {
        let connection = self.connection().await?;
        let sections = Self::load_sections(&connection).await.map_err(|error| {
            let failure = plex_failure(
                &error,
                "source_discovery_failed",
                "Plex libraries could not be discovered.",
            );
            tracing::warn!(
                failure.code = %failure.code,
                failure.category = ?failure.kind,
                event.name = "discovery_failed", "Plex source discovery failed"
            );
            failure
        })?;
        let sources: Vec<_> = sections
            .into_iter()
            .map(|section| Self::source_snapshot(&connection, section))
            .collect();
        tracing::info!(
            source_count = sources.len(),
            event.name = "sources_discovered",
            "Plex sources discovered"
        );
        Ok(DiscoverSourcesResult { sources })
    }

    async fn read_asset(&self, request: ReadAssetRequest) -> ControlResult<ReadAssetResult> {
        self.read_asset_content(request.owner, request.asset_key, request.maximum_bytes)
            .await
    }

    async fn shutdown(&self, _grace_period: Option<Duration>) {
        self.authentications.lock().await.clear();
        *self.connection.write().await = None;
    }
}

impl PlexConnection {
    fn account_key(&self) -> Key {
        match self.user_id {
            Some(account) => {
                mapping::account_key(&format!("{}:{account}", self.server.machine_identifier))
            }
            None => mapping::account_key(&format!("{}:unbound", self.server.machine_identifier)),
        }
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
        "artist" => ["8", "9", "10"]
            .into_iter()
            .map(|media_type| (path.clone(), Some(media_type)))
            .collect(),
        _ => vec![(path, None)],
    }
}

fn set_secret(key: &str, value: Vec<u8>) -> SecretPatch {
    SecretPatch::Set {
        key: key.to_owned(),
        value,
    }
}
