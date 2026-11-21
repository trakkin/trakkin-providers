use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use reqwest::Method;
use tokio::sync::Mutex;
use trakkin_provider_sdk::control::{ControlResult, Failure, model::*};
use uuid::Uuid;

use super::{PlexAdapter, operation_failure, plex_failure, set_secret};
use crate::{
    PRODUCT_NAME,
    client::{PlexClient, PlexError},
    mapping,
    model::Pin as PlexPin,
};

pub(super) const PIN_METHOD: &str = "plex/pin";
const POLL_INTERVAL: Duration = Duration::from_secs(2);

const MAX_PENDING: usize = 8;

pub(super) struct PendingAuthentication {
    pin_id: u64,
    code: String,
    expires_at: Instant,
    poll: Mutex<()>,
}

impl PlexAdapter {
    pub(super) async fn start_pin(
        &self,
        request: StartAuthenticationRequest,
    ) -> ControlResult<AuthenticationProgress> {
        let result = self.begin_pin(&request.method).await;
        match &result {
            Ok(_) => tracing::info!(
                authentication.status = "AUTHENTICATION_STATUS_INPUT_REQUIRED",
                event.name = "authentication_started",
                "Plex authentication started"
            ),
            Err(failure) => tracing::warn!(
                failure.code = %failure.code,
                failure.category = ?failure.kind,
                event.name = "authentication_failed", "Plex authentication could not be started"
            ),
        }
        result
    }

    async fn begin_pin(&self, method: &str) -> ControlResult<AuthenticationProgress> {
        if method != PIN_METHOD {
            return Err(operation_failure(
                FailureKind::InvalidInput,
                "authentication_method_unknown",
                "The requested authentication method is not supported.",
            ));
        }
        let start_failure = |error: PlexError| {
            plex_failure(
                &error,
                "authentication_start_failed",
                "Plex authentication could not be started.",
            )
        };
        let cloud = PlexClient::new(
            &self.cloud_base_url,
            None,
            self.client_identifier.to_string(),
        )
        .map_err(start_failure)?;
        let pin = cloud
            .request_json::<PlexPin>(Method::POST, "/api/v2/pins", &[("strong", "true")])
            .await
            .map_err(start_failure)?;
        if pin.code.trim().is_empty() || pin.expires_in == Some(0) {
            return Err(invalid_pin());
        }
        let now = Instant::now();
        let expires_at = now
            .checked_add(Duration::from_secs(pin.expires_in.unwrap_or(300)))
            .ok_or_else(invalid_pin)?;
        let authentication_id = Uuid::new_v4().to_string();
        let mut attempts = self.authentications.lock().await;
        attempts.retain(|_, pending| pending.expires_at > now);
        if attempts.len() >= MAX_PENDING {
            return Err(operation_failure(
                FailureKind::Conflict,
                "authentication_unavailable",
                "Cannot start another Plex authentication.",
            ));
        }
        attempts.insert(
            authentication_id.clone(),
            Arc::new(PendingAuthentication {
                pin_id: pin.id,
                code: pin.code.clone(),
                expires_at,
                poll: Mutex::new(()),
            }),
        );
        Ok(AuthenticationProgress {
            authentication_id,
            state: AuthenticationState::InputRequired {
                prompt: authentication_prompt(&self.client_identifier, &pin.code),
                retry_after: Some(POLL_INTERVAL),
            },
        })
    }

    pub(super) async fn continue_pin(
        &self,
        authentication_id: String,
        credentials: Credentials,
    ) -> ControlResult<AuthenticationProgress> {
        let pending = self
            .authentications
            .lock()
            .await
            .get(&authentication_id)
            .cloned()
            .ok_or_else(authentication_not_found)?;
        let _poll = pending.poll.try_lock().map_err(|_| {
            operation_failure(
                FailureKind::Conflict,
                "authentication_in_progress",
                "Plex authentication is already being checked.",
            )
        })?;
        let state = if Instant::now() >= pending.expires_at {
            self.authentications.lock().await.remove(&authentication_id);
            AuthenticationState::Expired
        } else {
            let check_failure = |error: PlexError| {
                plex_failure(
                    &error,
                    "authentication_check_failed",
                    "Plex authentication status could not be checked.",
                )
            };
            let cloud = PlexClient::new(
                &self.cloud_base_url,
                None,
                self.client_identifier.to_string(),
            )
            .map_err(check_failure)?;
            let pin = cloud
                .get_json::<PlexPin>(&format!("/api/v2/pins/{}", pending.pin_id))
                .await
                .map_err(check_failure)?;
            let mut attempts = self.authentications.lock().await;
            if !attempts.contains_key(&authentication_id) {
                AuthenticationState::Cancelled
            } else if Instant::now() >= pending.expires_at {
                attempts.remove(&authentication_id);
                AuthenticationState::Expired
            } else if pin.id != pending.pin_id || pin.code != pending.code {
                return Err(invalid_pin());
            } else if let Some(token) = pin.auth_token {
                if token.trim().is_empty() {
                    return Err(invalid_pin());
                }
                attempts.remove(&authentication_id);
                drop(attempts);
                credentials
                    .update(vec![
                        set_secret("account_token", token.into_bytes()),
                        set_secret(
                            "client_identifier",
                            self.client_identifier.as_bytes().to_vec(),
                        ),
                        SecretPatch::Remove {
                            key: "token".into(),
                        },
                    ])
                    .await?;
                AuthenticationState::Completed {
                    accounts: vec![AccountSnapshot {
                        key: mapping::key("account:plex"),
                        display_name: "Plex account".to_owned(),
                    }],
                }
            } else {
                AuthenticationState::Waiting {
                    prompt: Some(authentication_prompt(
                        &self.client_identifier,
                        &pending.code,
                    )),
                    retry_after: Some(POLL_INTERVAL),
                }
            }
        };
        let status = match &state {
            AuthenticationState::Completed { .. } => Some("AUTHENTICATION_STATUS_COMPLETED"),
            AuthenticationState::Expired => Some("AUTHENTICATION_STATUS_EXPIRED"),
            _ => None,
        };
        if let Some(status) = status {
            tracing::info!(
                authentication.status = %status,
                event.name = "authentication_finished", "Plex authentication finished"
            );
        }
        Ok(AuthenticationProgress {
            authentication_id,
            state,
        })
    }

    pub(super) async fn cancel_pin(&self, authentication_id: &str) -> ControlResult<()> {
        if self
            .authentications
            .lock()
            .await
            .remove(authentication_id)
            .is_some()
        {
            tracing::info!(
                event.name = "authentication_cancelled",
                "Plex authentication cancelled"
            );
            Ok(())
        } else {
            let failure = authentication_not_found();
            tracing::warn!(
                failure.code = %failure.code,
                failure.category = ?failure.kind,
                event.name = "authentication_failed", "Plex authentication cancellation failed"
            );
            Err(failure)
        }
    }
}

fn invalid_pin() -> Failure {
    operation_failure(
        FailureKind::InvalidData,
        "invalid_pin",
        "Plex returned an invalid authentication challenge.",
    )
}

fn authentication_not_found() -> Failure {
    operation_failure(
        FailureKind::InvalidInput,
        "authentication_not_found",
        "The Plex authentication attempt was not found.",
    )
}

fn authentication_prompt(client_identifier: &str, code: &str) -> AuthenticationPrompt {
    let fragment = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("clientID", client_identifier)
        .append_pair("code", code)
        .append_pair("context[device][product]", PRODUCT_NAME)
        .finish();
    AuthenticationPrompt {
        message: "Open Plex to authorize this connection.".to_owned(),
        verification_url: format!("https://app.plex.tv/auth#?{fragment}"),
        user_code: code.to_owned(),
        fields: Vec::new(),
    }
}
