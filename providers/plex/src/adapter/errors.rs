use std::time::Duration;

use reqwest::StatusCode;
use trakkin_provider_sdk::common::{Failure, FailureKind, FailureRetryAdvice};

use super::SourceError;
use crate::client::PlexError;

fn kind(error: &PlexError) -> FailureKind {
    match error {
        PlexError::RateLimited(_) => FailureKind::RateLimited,
        PlexError::Deadline | PlexError::Transport(_) => FailureKind::Unavailable,
        PlexError::Response(StatusCode::UNAUTHORIZED) => FailureKind::Authentication,
        PlexError::Response(StatusCode::FORBIDDEN) => FailureKind::Permission,
        PlexError::Response(status) if status.is_server_error() => FailureKind::Unavailable,
        PlexError::InvalidBaseUrl | PlexError::AssetTooLarge => FailureKind::InvalidInput,
        _ => FailureKind::InvalidData,
    }
}

fn retry_delay(error: &PlexError) -> Option<u64> {
    match error {
        PlexError::RateLimited(Some(seconds)) if *seconds > 0 => {
            Some((*seconds).min(315_576_000_000))
        }
        _ => None,
    }
}

pub(super) fn native_failure(error: PlexError) -> Failure {
    let failure = Failure::new(kind(&error), error.to_string());
    apply_retry_advice(&error, failure)
}

pub(super) fn source_failure(error: SourceError) -> Failure {
    match error {
        SourceError::Native(error) => native_failure(error),
        SourceError::InvalidKey => Failure::invalid("invalid Plex library key"),
        SourceError::Unknown => Failure::invalid("Plex library is no longer available"),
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
    match retry_delay(error) {
        Some(delay) => failure.with_retry_after(Duration::from_secs(delay)),
        None => failure,
    }
}

pub(super) fn operation_failure(kind: FailureKind, code: &str, message: &str) -> Failure {
    Failure {
        retry: FailureRetryAdvice::NotRetryable,
        ..Failure::coded(kind, code, message)
    }
}

pub(super) fn asset_source_failure(error: SourceError) -> Failure {
    match error {
        SourceError::InvalidKey => operation_failure(
            FailureKind::InvalidInput,
            "invalid_source_key",
            "The Plex source key is invalid.",
        ),
        SourceError::Unknown => operation_failure(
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
            let native = native_failure(PlexError::RateLimited(seconds));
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
