use std::process::ExitCode;

use trakkin_provider_anilist::AniListAdapter;
use trakkin_provider_sdk::run_provider;

#[tokio::main]
async fn main() -> ExitCode {
    run_provider(|_| Ok(AniListAdapter::default())).await
}
