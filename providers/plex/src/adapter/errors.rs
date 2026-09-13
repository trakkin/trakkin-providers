use trakkin_provider_sdk::common::{Failure, FailureKind, FailureRetryAdvice};

use crate::client::PlexError;

fn kind(error: &PlexError) -> FailureKind {
    match error {
        PlexError::InvalidUrl(_) | PlexError::NotFound => FailureKind::InvalidInput,
        PlexError::InvalidToken(_) | PlexError::Unauthorized => FailureKind::Authentication,
        PlexError::Transport(_) => FailureKind::Unavailable,
    }
}

pub(super) fn native_failure(error: PlexError) -> Failure {
    Failure::new(kind(&error), error.to_string())
}

pub(super) fn open_connection_failure(error: &PlexError) -> Failure {
    let (code, message) = match kind(error) {
        FailureKind::Authentication => (
            "connection_authentication_failed",
            "The Plex server rejected your token.",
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
    Failure::coded(kind(error), code, message)
}

pub(super) fn operation_failure(kind: FailureKind, code: &str, message: &str) -> Failure {
    Failure {
        retry: FailureRetryAdvice::NotRetryable,
        ..Failure::coded(kind, code, message)
    }
}
