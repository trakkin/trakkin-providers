use std::process::ExitCode;

use serde::Deserialize;
use trakkin_provider_plex::{PlexClient, PlexLibrary};
use trakkin_provider_sdk::run_provider;

#[derive(Deserialize)]
struct Settings {
    url: String,
    token: String,
}

#[tokio::main]
async fn main() -> ExitCode {
    run_provider(|settings: Settings| {
        let client = PlexClient::new(&settings.url, &settings.token)?;
        Ok(PlexLibrary::new(client))
    })
    .await
}
