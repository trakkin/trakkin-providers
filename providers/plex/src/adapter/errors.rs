use std::time::Duration;

use reqwest::StatusCode;
use trakkin_provider_sdk::common::{Failure, FailureKind};

use super::SourceError;
use crate::client::PlexError;

fn kind(error: &PlexError) -> FailureKind {
    match error {
        PlexError::RateLimited(_) => FailureKind::RateLimited,
        PlexError::Deadline | PlexError::Transport(_) => FailureKind::Unavailable,
        PlexError::Response(StatusCode::UNAUTHORIZED) => FailureKind::Authentication,
        PlexError::Response(StatusCode::FORBIDDEN) => FailureKind::Permission,
        PlexError::Response(status) if status.is_server_error() => FailureKind::Unavailable,
        PlexError::InvalidBaseUrl | PlexError::ImageTooLarge => FailureKind::InvalidInput,
        _ => FailureKind::InvalidData,
    }
}

impl From<PlexError> for Failure {
    fn from(error: PlexError) -> Self {
        apply_retry_advice(&error, Self::new(kind(&error), error.to_string()))
    }
}

impl From<SourceError> for Failure {
    fn from(error: SourceError) -> Self {
        match error {
            SourceError::Native(error) => error.into(),
            SourceError::InvalidKey => Self::invalid("invalid Plex library key"),
            SourceError::Unknown => Self::invalid("Plex library is no longer available"),
        }
    }
}

pub(super) fn open_connection_failure(error: &PlexError) -> Failure {
    let (code, message) = match kind(error) {
        FailureKind::Authentication => (
            "connection_authentication_failed",
            "The Plex server rejected your token. Sign in to Plex again.",
        ),
        FailureKind::Permission => (
            "connection_authorization_failed",
            "This Plex account doesn't have access to the server.",
        ),
        FailureKind::InvalidData => (
            "connection_invalid_response",
            "The Plex server returned an invalid response.",
        ),
        FailureKind::Unavailable => (
            "connection_unavailable",
            "The Plex server could not be reached.",
        ),
        _ => ("connection_failed", "The Plex server could not be opened."),
    };
    plex_failure(error, code, message)
}

pub(super) fn plex_failure(error: &PlexError, code: &str, message: &str) -> Failure {
    apply_retry_advice(error, Failure::coded(kind(error), code, message))
}

fn apply_retry_advice(error: &PlexError, failure: Failure) -> Failure {
    match error {
        PlexError::RateLimited(Some(seconds)) if *seconds > 0 => {
            failure.with_retry_after(Duration::from_secs((*seconds).min(315_576_000_000)))
        }
        _ => failure,
    }
}

pub(super) fn image_source_failure(error: SourceError) -> Failure {
    match error {
        SourceError::InvalidKey => Failure::coded(
            FailureKind::InvalidInput,
            "invalid_source_key",
            "The Plex source key is invalid.",
        ),
        SourceError::Unknown => Failure::coded(
            FailureKind::InvalidInput,
            "source_not_found",
            "The Plex source is unknown.",
        ),
        SourceError::Native(error) => plex_failure(
            &error,
            "source_refresh_failed",
            "The Plex library could not be refreshed.",
        ),
    }
}

#[cfg(test)]
mod tests {
    use trakkin_provider_sdk::common::FailureRetryAdvice;

    use super::*;

    #[test]
    fn native_rate_limit_uses_valid_retry_advice_in_both_interfaces() {
        for (seconds, expected) in [(None, None), (Some(0), None), (Some(2), Some(2))] {
            let failure = plex_failure(&PlexError::RateLimited(seconds), "rate_limited", "wait");
            assert_eq!(failure.kind, FailureKind::RateLimited);
            assert_eq!(
                failure.retry,
                expected.map_or(FailureRetryAdvice::Retryable, |delay| {
                    FailureRetryAdvice::retry_after(Duration::from_secs(delay))
                })
            );
            let native = Failure::from(PlexError::RateLimited(seconds));
            assert_eq!(native.kind, failure.kind);
            assert_eq!(native.code, failure.code);
            assert_eq!(native.retry, failure.retry);
            assert_eq!(
                native.retry_after_milliseconds(),
                expected.map(|seconds| seconds * 1000)
            );
        }
    }
}
