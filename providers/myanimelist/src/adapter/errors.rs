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
            Error::OAuthClientRejected => Failure::coded(
                Authentication,
                "oauth_client_rejected",
                "MyAnimeList rejected the OAuth client.",
            ),
            Error::AuthorizationCodeRejected => Failure::coded(
                Authentication,
                "authorization_code_rejected",
                "MyAnimeList rejected the authorization code. Cancel and reconnect to get a new redirect URL.",
            ),
            Error::RefreshTokenRejected => Failure::coded(
                Authentication,
                "refresh_token_rejected",
                "MyAnimeList rejected the refresh token. Reconnect your account.",
            ),
            Error::TokenRequestRejected => Failure::coded(
                Authentication,
                "token_request_rejected",
                "MyAnimeList rejected the OAuth token request.",
            ),
            Error::AccountChanged => Failure::coded(
                Authentication,
                "account_changed",
                "The new credentials belong to a different MyAnimeList account.",
            ),
            Error::Forbidden => Failure::new(Permission, "MyAnimeList request is forbidden"),
            Error::NotFound => {
                Failure::coded(InvalidInput, "not_found", "MyAnimeList resource not found")
            }
            Error::InvalidRequest => Failure::invalid("MyAnimeList rejected the request"),
            Error::RateLimited(delay) => {
                Failure::new(RateLimited, "MyAnimeList rate limit reached").with_retry_after(delay)
            }
            Error::Deadline => Failure::coded(
                Unavailable,
                "deadline",
                "Insufficient time for a MyAnimeList request",
            ),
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
            Error::ResponseTooLarge => Failure::coded(
                InvalidData,
                "response_limit",
                "MyAnimeList response exceeds the size limit",
            ),
            Error::InvalidResponse => Failure::coded(
                InvalidData,
                "invalid_myanimelist_response",
                "Invalid MyAnimeList response",
            ),
        }
    }
}
