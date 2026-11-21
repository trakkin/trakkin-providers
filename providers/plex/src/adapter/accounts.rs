use trakkin_provider_sdk::control::{
    ControlResult, Failure,
    model::{ConfigurationField, ConfigurationOption, FailureKind, ScalarValue},
};

use super::{PlexAdapter, PlexSettings, open_connection_failure, operation_failure};
use crate::{
    client::PlexClient,
    model::{PlexAccount, Resource, ServerInfo},
};

#[derive(Clone)]
pub(super) struct ServerAccount {
    pub id: u64,
    pub name: String,
}

#[derive(serde::Deserialize)]
struct CloudUsers {
    #[serde(rename = "User", default)]
    users: Vec<CloudUser>,
}

#[derive(serde::Deserialize)]
struct CloudUser {
    #[serde(rename = "@id")]
    id: u64,
    #[serde(rename = "@username", default)]
    username: String,
    #[serde(rename = "@title", default)]
    title: String,
}

#[derive(serde::Deserialize)]
struct SharedServers {
    #[serde(rename = "SharedServer", default)]
    shares: Vec<SharedServer>,
}

#[derive(serde::Deserialize)]
struct SharedServer {
    #[serde(rename = "@userID")]
    user_id: u64,
    #[serde(rename = "@accessToken")]
    access_token: String,
}

pub(super) struct ResolvedUser {
    pub client: PlexClient,
    pub server: ServerInfo,
    pub user: ServerAccount,
    pub fields: Vec<ConfigurationField>,
    pub webhook_account: Option<u64>,
    pub community: Option<super::community::Community>,
}

pub(super) struct ServerUsers {
    machine_identifier: String,
    signed_in_id: u64,
    signed_in_uuid: Option<String>,
    owner_id: u64,
    owner_token: String,
    users: Vec<ServerAccount>,
    shares: Vec<SharedServer>,
}

impl ServerUsers {
    pub(super) fn select(&self, id: Option<u64>) -> ControlResult<&ServerAccount> {
        self.users
            .iter()
            .find(|user| user.id == id.unwrap_or(self.owner_id))
            .ok_or_else(|| {
                account_failure(
                    "plex_user_not_allowed",
                    "The selected Plex user is not permitted for this sign-in.",
                )
            })
    }

    pub(super) fn fields(&self, selected: Option<u64>) -> Vec<ConfigurationField> {
        let mut fields = PlexAdapter::configuration_fields();
        for field in fields.iter_mut().filter(|field| field.key == "user_id") {
            field.required = true;
            field.options = self
                .users
                .iter()
                .map(|user| ConfigurationOption {
                    value: ScalarValue::Integer(user.id as i64),
                    display_name: user.name.clone(),
                })
                .collect();
            field.default_value = Some(ScalarValue::Integer(
                selected.unwrap_or(self.owner_id) as i64
            ));
            field.placeholder.clear();
        }
        fields
    }
}

impl PlexAdapter {
    pub(super) async fn server_users(&self, settings: &PlexSettings) -> ControlResult<ServerUsers> {
        let client_id = settings
            .client_identifier
            .as_deref()
            .unwrap_or(&self.client_identifier);
        let credential = settings.account_token.as_ref().ok_or_else(|| {
            account_failure(
                "plex_sign_in_required",
                "Sign in with Plex before selecting a server user.",
            )
        })?;
        let cloud = PlexClient::new(&self.cloud_base_url, Some(credential.clone()), client_id)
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
        if identity.machine_identifier.is_empty()
            || !identity
                .machine_identifier
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        {
            return Err(account_failure(
                "plex_server_invalid",
                "Plex returned an invalid server identity.",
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
        let administrator = resource.owned;
        let own_id = if administrator { 1 } else { signed_in.id };
        let root_token = resource
            .access_token
            .filter(|token| !token.is_empty())
            .ok_or_else(|| {
                account_failure(
                    "connection_server_access_denied",
                    "The signed-in Plex account does not have access to this server.",
                )
            })?;
        let (users, shares) = if administrator {
            let path = format!(
                "/api/servers/{}/shared_servers",
                identity.machine_identifier
            );
            let (directory, shares) = tokio::try_join!(
                cloud.get_xml::<CloudUsers>("/api/users/"),
                cloud.get_xml::<SharedServers>(&path),
            )
            .map_err(|error| open_connection_failure(&error))?;
            (
                selectable_server_accounts(
                    &directory.users,
                    &shares.shares,
                    signed_in.display_name(),
                ),
                shares.shares,
            )
        } else {
            (
                vec![ServerAccount {
                    id: own_id,
                    name: signed_in.display_name().into(),
                }],
                Vec::new(),
            )
        };
        let identities: std::collections::HashSet<_> = users.iter().map(|user| user.id).collect();
        if users.is_empty()
            || users.len() > 256
            || identities.len() != users.len()
            || users.iter().any(|user| {
                user.id == 0 || user.id > i64::MAX as u64 || user.name.trim().is_empty()
            })
        {
            tracing::warn!(
                event.name = "plex.user_list_invalid",
                user.count = users.len(),
                user.unique_count = identities.len(),
                user.invalid_id_count = users
                    .iter()
                    .filter(|user| user.id == 0 || user.id > i64::MAX as u64)
                    .count(),
                user.unnamed_count = users
                    .iter()
                    .filter(|user| user.name.trim().is_empty())
                    .count(),
                "Plex account list failed identity validation"
            );
            return Err(account_failure(
                "plex_users_invalid",
                "Plex returned an invalid server user list.",
            ));
        }
        Ok(ServerUsers {
            machine_identifier: identity.machine_identifier,
            signed_in_id: signed_in.id,
            signed_in_uuid: signed_in.uuid,
            owner_id: own_id,
            owner_token: root_token,
            users,
            shares,
        })
    }

    pub(super) async fn resolve_user(
        &self,
        settings: &PlexSettings,
    ) -> ControlResult<ResolvedUser> {
        let directory = self.server_users(settings).await?;
        let selected = directory.select(settings.user_id)?.clone();
        let fields = directory.fields(Some(selected.id));
        let token = if selected.id == directory.owner_id {
            directory.owner_token
        } else {
            let mut matches = directory
                .shares
                .iter()
                .filter(|share| share.user_id == selected.id && !share.access_token.is_empty());
            let share = matches.next().ok_or_else(|| {
                account_failure(
                    "plex_user_access_unavailable",
                    "Plex did not issue server access for the selected user.",
                )
            })?;
            if matches.next().is_some() {
                return Err(account_failure(
                    "plex_user_access_ambiguous",
                    "Plex returned ambiguous access for the selected user.",
                ));
            }
            share.access_token.clone()
        };
        let client_id = settings
            .client_identifier
            .as_deref()
            .unwrap_or(&self.client_identifier);
        let client = PlexClient::new(&settings.server_url, Some(token), client_id)
            .map_err(|error| open_connection_failure(&error))?;
        let server: ServerInfo = client
            .get_container("")
            .await
            .map_err(|error| open_connection_failure(&error))?;
        if server.machine_identifier != directory.machine_identifier {
            return Err(account_failure(
                "plex_server_changed",
                "Plex server identity changed during user selection.",
            ));
        }
        let community = if selected.id == directory.owner_id
            && self.cloud_base_url.as_ref() == "https://plex.tv"
        {
            directory.signed_in_uuid.and_then(|account| {
                super::community::Community::new(
                    account,
                    settings.account_token.as_ref()?,
                    client_id,
                )
                .ok()
            })
        } else {
            None
        };
        Ok(ResolvedUser {
            client,
            server,
            webhook_account: Some(if selected.id == 1 {
                directory.signed_in_id
            } else {
                selected.id
            }),
            user: selected,
            community,
            fields,
        })
    }
}

fn selectable_server_accounts(
    directory: &[CloudUser],
    shares: &[SharedServer],
    owner_name: &str,
) -> Vec<ServerAccount> {
    let mut users = vec![ServerAccount {
        id: 1,
        name: owner_name.into(),
    }];
    users.extend(directory.iter().filter_map(|user| {
        let name = if user.username.trim().is_empty() {
            user.title.trim()
        } else {
            user.username.trim()
        };
        (user.id > 1
            && !name.is_empty()
            && shares
                .iter()
                .any(|share| share.user_id == user.id && !share.access_token.is_empty()))
        .then(|| ServerAccount {
            id: user.id,
            name: name.into(),
        })
    }));
    users
}

fn account_failure(code: &str, message: &str) -> Failure {
    operation_failure(FailureKind::Permission, code, message)
}
