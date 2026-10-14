use trakkin_provider_sdk::control::{ControlResult, Failure, model::FailureKind};

use super::{PlexAdapter, PlexSettings, open_connection_failure, operation_failure};
use crate::{
    client::PlexClient,
    model::{PlexAccount, Resource, ServerInfo},
};

pub(super) struct ServerAccount {
    pub id: u64,
    pub name: String,
}

pub(super) struct ResolvedUser {
    pub client: PlexClient,
    pub server: ServerInfo,
    pub user: ServerAccount,
}

impl PlexAdapter {
    pub(super) async fn resolve_user(
        &self,
        settings: &PlexSettings,
        account_token: &str,
    ) -> ControlResult<ResolvedUser> {
        let client_id = settings
            .client_identifier
            .as_deref()
            .unwrap_or(&self.client_identifier);
        let cloud = PlexClient::new(
            &self.cloud_base_url,
            Some(account_token.to_owned()),
            client_id,
        )
        .map_err(|error| open_connection_failure(&error))?;
        let server = PlexClient::new(&settings.server_url, None, client_id)
            .map_err(|error| open_connection_failure(&error))?;
        let (signed_in, identity, resources) = tokio::try_join!(
            cloud.get_json::<PlexAccount>("/api/v2/user"),
            server.get_container::<ServerInfo>("/identity"),
            cloud.request_json::<Vec<Resource>>(
                reqwest::Method::GET,
                "/api/v2/resources",
                &[
                    ("includeHttps", "1"),
                    ("includeRelay", "1"),
                    ("includeIPv6", "1")
                ],
            ),
        )
        .map_err(|error| open_connection_failure(&error))?;
        if signed_in.id == 0 || signed_in.display_name().is_empty() {
            return Err(account_failure(
                "plex_user_invalid",
                "Plex did not identify the signed-in user.",
            ));
        }
        let resource = resources
            .into_iter()
            .find(|resource| {
                resource.client_identifier == identity.machine_identifier
                    && resource.provides.split(',').any(|value| value == "server")
            })
            .ok_or_else(|| {
                account_failure(
                    "connection_server_not_found",
                    "The signed-in Plex account does not include this server.",
                )
            })?;
        let token = resource
            .access_token
            .filter(|token| !token.is_empty())
            .ok_or_else(|| {
                account_failure(
                    "connection_server_access_denied",
                    "The signed-in Plex account does not have access to this server.",
                )
            })?;
        let client = PlexClient::new(&settings.server_url, Some(token), client_id)
            .map_err(|error| open_connection_failure(&error))?;
        let server: ServerInfo = client
            .get_container("")
            .await
            .map_err(|error| open_connection_failure(&error))?;
        Ok(ResolvedUser {
            client,
            server,
            user: ServerAccount {
                id: signed_in.id,
                name: signed_in.display_name().into(),
            },
        })
    }
}

fn account_failure(code: &str, message: &str) -> Failure {
    operation_failure(FailureKind::Permission, code, message)
}
