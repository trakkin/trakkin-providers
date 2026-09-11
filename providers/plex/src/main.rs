use std::process::ExitCode;

use trakkin_provider_plex::PlexAdapter;
use trakkin_provider_sdk::run_provider;

#[tokio::main]
async fn main() -> ExitCode {
    run_provider(|instance| Ok(PlexAdapter::new(instance))).await
}
