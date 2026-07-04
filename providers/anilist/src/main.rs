use std::process::ExitCode;

use serde::Deserialize;
use trakkin_provider_anilist::{AniListClient, AniListLibrary};
use trakkin_provider_sdk::run_provider;

#[derive(Deserialize)]
struct Settings {
    token: String,
}

#[tokio::main]
async fn main() -> ExitCode {
    run_provider(|settings: Settings| Ok(AniListLibrary::new(AniListClient::new(&settings.token)?)))
        .await
}
