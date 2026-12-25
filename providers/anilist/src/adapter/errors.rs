use std::time::Duration;

use trakkin_provider_sdk::common::{Failure, FailureKind};

use crate::client::AniListError;

impl From<AniListError> for Failure {
    fn from(error: AniListError) -> Self {
        let (kind, code) = match error {
            AniListError::Authentication => {
                (FailureKind::Authentication, "authentication_rejected")
            }
            AniListError::Permission => (FailureKind::Permission, "permission_denied"),
            AniListError::QuotaHold(_) | AniListError::RateLimited(_) => {
                (FailureKind::RateLimited, "rate_limited")
            }
            AniListError::Deadline => (FailureKind::Unavailable, "deadline"),
            AniListError::Transport => (FailureKind::Unavailable, "transport_unavailable"),
            AniListError::Configuration => (FailureKind::InvalidInput, "invalid_configuration"),
            AniListError::ResponseTooLarge => (FailureKind::InvalidData, "response_limit"),
            AniListError::RequestTooLarge => (FailureKind::InvalidInput, "request_limit"),
            AniListError::Http(500..=599) => (FailureKind::Unavailable, "anilist_unavailable"),
            _ => (FailureKind::InvalidData, "invalid_anilist_response"),
        };
        let failure = Failure::coded(kind, code, error.to_string());
        match error {
            AniListError::QuotaHold(seconds) | AniListError::RateLimited(seconds) => {
                failure.with_retry_after(Duration::from_secs(seconds.min(3600)))
            }
            _ => failure,
        }
    }
}

#[cfg(test)]
mod tests {
    use trakkin_provider_sdk::common::FailureRetryAdvice;

    use super::*;

    #[test]
    fn native_failures_keep_reason_and_retry_advice() {
        for (error, kind, code, retry) in [
            (
                AniListError::RequestTooLarge,
                FailureKind::InvalidInput,
                "request_limit",
                FailureRetryAdvice::NotRetryable,
            ),
            (
                AniListError::Http(503),
                FailureKind::Unavailable,
                "anilist_unavailable",
                FailureRetryAdvice::Retryable,
            ),
            (
                AniListError::RateLimited(7),
                FailureKind::RateLimited,
                "rate_limited",
                FailureRetryAdvice::retry_after(Duration::from_secs(7)),
            ),
            (
                AniListError::ResponseTooLarge,
                FailureKind::InvalidData,
                "response_limit",
                FailureRetryAdvice::NotRetryable,
            ),
        ] {
            let failure = Failure::from(error);
            assert_eq!(
                (failure.kind, failure.code.as_str(), failure.retry),
                (kind, code, retry)
            );
        }
    }
}
