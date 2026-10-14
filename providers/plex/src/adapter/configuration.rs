use std::collections::HashSet;

use trakkin_provider_sdk::control::model::{
    ConfigurationField, ConfigurationValue, ConfigurationValueKind, FieldProblem, ScalarValue,
    SecretValue,
};

use super::PlexAdapter;
use crate::client::PlexClient;

#[derive(Clone, Debug)]
pub(super) struct PlexSettings {
    pub(super) server_url: String,
    pub(super) user_id: Option<u64>,
    pub(super) account_token: Option<String>,
    pub(super) token: Option<String>,
    pub(super) client_identifier: Option<String>,
}

impl PlexAdapter {
    pub(super) fn configuration_fields() -> Vec<ConfigurationField> {
        vec![
            ConfigurationField {
                required: true,
                placeholder: "http://localhost:32400".to_owned(),
                ..ConfigurationField::new(
                    "server_url",
                    "Plex server URL",
                    ConfigurationValueKind::Text,
                )
            },
            ConfigurationField {
                options_only: true,
                placeholder: "Sign in to load Plex users".into(),
                ..ConfigurationField::new("user_id", "Plex user", ConfigurationValueKind::Integer)
            },
        ]
    }
}

impl PlexSettings {
    pub(super) fn parse(
        settings: &[ConfigurationValue],
        secrets: &[SecretValue],
    ) -> Result<Self, Vec<FieldProblem>> {
        let mut server_url = None;
        let mut user_id = None;
        let mut account_token = None;
        let mut token = None;
        let mut client_identifier = None;
        let mut problems = Vec::new();
        let mut seen = HashSet::new();
        for setting in settings {
            if !seen.insert(setting.key.as_str()) {
                problems.push(field_problem(
                    &setting.key,
                    "duplicate_field",
                    "Field is duplicated.",
                ));
                continue;
            }
            match setting.key.as_str() {
                "server_url" => match text(&setting.value) {
                    Some(value) if PlexClient::new(value, None, "validation").is_ok() => {
                        server_url = Some(value.to_owned());
                    }
                    Some(_) => problems.push(field_problem(
                        "server_url",
                        "invalid_url",
                        "Enter an HTTP or HTTPS Plex server URL without credentials or a query.",
                    )),
                    None => problems.push(field_problem(
                        "server_url",
                        "invalid_type",
                        "Plex server URL must be text.",
                    )),
                },
                "user_id" => match &setting.value {
                    ScalarValue::Integer(value) if *value > 0 => user_id = Some(*value as u64),
                    _ => problems.push(field_problem(
                        "user_id",
                        "invalid_account",
                        "Select an available Plex user.",
                    )),
                },
                _ => problems.push(field_problem(
                    &setting.key,
                    "unknown_field",
                    "This connection field is not supported.",
                )),
            }
        }
        seen.clear();
        for secret in secrets {
            if !seen.insert(secret.key.as_str()) {
                problems.push(field_problem(
                    &secret.key,
                    "duplicate_field",
                    "Field is duplicated.",
                ));
                continue;
            }
            let (destination, label) = match secret.key.as_str() {
                "account_token" => (&mut account_token, "Plex account token"),
                "token" => (&mut token, "Plex token"),
                "client_identifier" => (&mut client_identifier, "Plex client identifier"),
                _ => {
                    problems.push(field_problem(
                        &secret.key,
                        "unknown_field",
                        "This connection secret is not supported.",
                    ));
                    continue;
                }
            };
            match std::str::from_utf8(&secret.value) {
                Ok("") => problems.push(field_problem(
                    &secret.key,
                    "required",
                    &format!("{label} is required."),
                )),
                Ok(value) => *destination = Some(value.to_owned()),
                Err(_) => problems.push(field_problem(
                    &secret.key,
                    "invalid_type",
                    &format!("{label} must be UTF-8 text."),
                )),
            }
        }
        if server_url.is_none() && !problems.iter().any(|problem| problem.path == "server_url") {
            problems.push(field_problem(
                "server_url",
                "required",
                "Plex server URL is required.",
            ));
        }
        if account_token.is_none()
            && token.is_none()
            && !problems
                .iter()
                .any(|problem| matches!(problem.path.as_str(), "account_token" | "token"))
        {
            problems.push(field_problem(
                "token",
                "required",
                "Plex token is required.",
            ));
        }
        if problems.is_empty() {
            Ok(Self {
                server_url: server_url.expect("validated server URL"),
                user_id,
                account_token,
                token,
                client_identifier,
            })
        } else {
            Err(problems)
        }
    }
}

pub(super) fn field_problem(path: &str, code: &str, message: &str) -> FieldProblem {
    FieldProblem {
        path: path.to_owned(),
        code: code.to_owned(),
        message: message.to_owned(),
    }
}

fn text(value: &ScalarValue) -> Option<&str> {
    match value {
        ScalarValue::Text(text) => Some(text),
        _ => None,
    }
}
