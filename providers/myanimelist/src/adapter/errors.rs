use trakkin_provider_sdk::common::{Failure, FailureKind};

use crate::client::Error;

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        use FailureKind::*;
        match error {
            Error::InvalidEndpoint => Failure::invalid("Invalid MyAnimeList endpoint"),
            Error::InvalidCredentials => Failure::invalid("Invalid MyAnimeList credentials"),
            Error::Unauthorized => Failure::coded(
                Authentication,
                "authentication_rejected",
                "MyAnimeList rejected the access token. Reconnect your account.",
            ),
            Error::Forbidden => Failure::new(Permission, "MyAnimeList request is forbidden"),
            Error::NotFound => {
                Failure::coded(InvalidInput, "not_found", "MyAnimeList resource not found")
            }
            Error::InvalidRequest => Failure::invalid("MyAnimeList rejected the request"),
            Error::RateLimited(delay) => {
                Failure::new(RateLimited, "MyAnimeList rate limit reached").with_retry_after(delay)
            }
            Error::Transport => Failure::coded(
                Unavailable,
                "transport_unavailable",
                "MyAnimeList request failed",
            ),
            Error::Unavailable => Failure::coded(
                Unavailable,
                "myanimelist_unavailable",
                "MyAnimeList is unavailable",
            ),
            Error::InvalidResponse => Failure::coded(
                InvalidData,
                "invalid_myanimelist_response",
                "Invalid MyAnimeList response",
            ),
        }
    }
}
