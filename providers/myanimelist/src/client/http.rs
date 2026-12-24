use std::{
    net::IpAddr,
    time::{Duration, Instant, SystemTime},
};

use reqwest::{RequestBuilder, Response, StatusCode, Url, header};
use serde::de::DeserializeOwned;
use tokio::sync::Mutex;
use trakkin_provider_sdk::http::{bounded_body, content_type, retry_after};
use trakkin_provider_sdk::library::remaining_budget;

use super::{Error, Result};

const MAX_RESPONSE_BYTES: u64 = 4 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(15);
const API: &str = "https://api.myanimelist.net";
const OAUTH: &str = "https://myanimelist.net/v1/oauth2/token";

pub struct Client {
    pub(super) http: reqwest::Client,
    pub(super) api: String,
    pub(super) oauth: String,
    retry_at: Mutex<Option<Instant>>,
}

impl Client {
    pub fn new() -> Result<Self> {
        Self::build(API.into(), OAUTH.into())
    }

    pub fn with_endpoint(endpoint: &str) -> Result<Self> {
        let url = Url::parse(endpoint).map_err(|_| Error::InvalidEndpoint)?;
        let loopback = url.host_str().is_some_and(|host| {
            host.trim_matches(['[', ']'])
                .parse::<IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
        });
        if !loopback
            || url.scheme() != "http"
            || !url.username().is_empty()
            || url.password().is_some()
            || url.path() != "/"
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(Error::InvalidEndpoint);
        }
        let origin = url.origin().ascii_serialization();
        let oauth = format!("{origin}/v1/oauth2/token");
        Self::build(origin, oauth)
    }

    fn build(api: String, oauth: String) -> Result<Self> {
        let http = reqwest::Client::builder()
            .user_agent(concat!("Trakkin-MyAnimeList/", env!("CARGO_PKG_VERSION")))
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(5))
            .timeout(TIMEOUT)
            .build()?;
        Ok(Self {
            http,
            api,
            oauth,
            retry_at: Mutex::new(None),
        })
    }

    pub(super) async fn json<T: DeserializeOwned>(
        &self,
        request: RequestBuilder,
        minimum_budget: Duration,
    ) -> Result<T> {
        let response = self.send(request, minimum_budget).await?;
        decode(response).await
    }

    pub(super) async fn send(
        &self,
        request: RequestBuilder,
        minimum_budget: Duration,
    ) -> Result<Response> {
        let mut gate = self.retry_at.lock().await;
        if let Some(delay) = gate.and_then(|end| end.checked_duration_since(Instant::now())) {
            return Err(Error::RateLimited(delay));
        }
        let budget = remaining_budget().unwrap_or(Duration::MAX);
        if budget < minimum_budget {
            return Err(Error::Deadline);
        }
        let response = request
            .timeout(
                budget
                    .saturating_sub(Duration::from_millis(100))
                    .min(TIMEOUT),
            )
            .send()
            .await?;
        if response.status() == StatusCode::TOO_MANY_REQUESTS {
            let delay = retry_delay(response.headers(), SystemTime::now());
            *gate = Some(Instant::now() + delay);
            return Err(Error::RateLimited(delay));
        }
        Ok(response)
    }

    pub async fn image(&self, url: Url, maximum_bytes: u64) -> Result<(Vec<u8>, String)> {
        let response = self.http.get(url).send().await?;
        if !response.status().is_success() {
            return Err(Error::Unavailable);
        }
        let content_type = content_type(response.headers())
            .unwrap_or_default()
            .to_owned();
        Ok((
            bounded_body(response, maximum_bytes, Error::ResponseTooLarge).await?,
            content_type,
        ))
    }
}

pub(super) async fn decode<T: DeserializeOwned>(response: Response) -> Result<T> {
    match response.status() {
        StatusCode::UNAUTHORIZED => return Err(Error::Unauthorized),
        StatusCode::FORBIDDEN => return Err(Error::Forbidden),
        StatusCode::NOT_FOUND => return Err(Error::NotFound),
        StatusCode::REQUEST_TIMEOUT => return Err(Error::Unavailable),
        status if status.is_client_error() => return Err(Error::InvalidRequest),
        status if !status.is_success() => return Err(Error::Unavailable),
        _ => (),
    }
    let bytes = bounded_body(response, MAX_RESPONSE_BYTES, Error::ResponseTooLarge).await?;
    serde_json::from_slice(&bytes).map_err(|_| Error::InvalidResponse)
}

fn retry_delay(headers: &header::HeaderMap, now: SystemTime) -> Duration {
    retry_after(headers, now)
        .unwrap_or(Duration::from_secs(60))
        .clamp(Duration::from_secs(1), Duration::from_secs(3600))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_advice_respects_dates_and_bounds_invalid_or_extreme_delays() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_millis(1250);
        for (value, millis) in [
            ("Thu, 01 Jan 1970 00:00:06 GMT", 4750),
            ("Thu, 01 Jan 1970 00:00:00 GMT", 1000),
            ("12", 12000),
            ("0", 1000),
            ("18446744073709551615", 3600000),
            ("invalid", 60000),
        ] {
            let mut headers = header::HeaderMap::new();
            headers.insert(header::RETRY_AFTER, value.parse().unwrap());
            assert_eq!(retry_delay(&headers, now), Duration::from_millis(millis));
        }
    }
}
