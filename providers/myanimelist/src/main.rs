use std::process::ExitCode;

use trakkin_provider_myanimelist::MyAnimeListAdapter;
use trakkin_provider_sdk::run_provider;

#[tokio::main]
async fn main() -> ExitCode {
    run_provider(|_| MyAnimeListAdapter::new()).await
}
