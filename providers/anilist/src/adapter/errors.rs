use std::time::Duration;

use trakkin_provider_sdk::common::{Failure, FailureKind, FailureRetryAdvice};

use crate::client::AniListError;

pub(super) fn native_failure(error: AniListError) -> Failure {
    let (kind, code) = match error {
        AniListError::InvalidToken(_) | AniListError::Unauthorized => {
            (FailureKind::Authentication, "authentication_rejected")
        }
        AniListError::RateLimited(_) => (FailureKind::RateLimited, "rate_limited"),
        AniListError::Graphql(_) => (FailureKind::InvalidData, "invalid_anilist_response"),
        AniListError::Transport(_) => (FailureKind::Unavailable, "transport_unavailable"),
    };
    let failure = Failure::coded(kind, code, error.to_string());
    match error {
        AniListError::RateLimited(seconds) => {
            failure.with_retry_after(Duration::from_secs(seconds.min(3600)))
        }
        _ => failure,
    }
}

pub(super) fn operation_failure(kind: FailureKind, code: &str, message: &str) -> Failure {
    Failure {
        retry: FailureRetryAdvice::NotRetryable,
        ..Failure::coded(kind, code, message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_failures_keep_reason_and_retry_advice() {
        for (error, kind, code, retry) in [
            (
                AniListError::Unauthorized,
                FailureKind::Authentication,
                "authentication_rejected",
                FailureRetryAdvice::NotRetryable,
            ),
            (
                AniListError::RateLimited(7),
                FailureKind::RateLimited,
                "rate_limited",
                FailureRetryAdvice::retry_after(Duration::from_secs(7)),
            ),
        ] {
            let failure = native_failure(error);
            assert_eq!(
                (failure.kind, failure.code.as_str(), failure.retry),
                (kind, code, retry)
            );
        }
    }
}
