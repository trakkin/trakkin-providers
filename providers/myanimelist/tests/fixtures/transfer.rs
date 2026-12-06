use std::{io, os::unix::net::UnixStream, process::ExitCode};

use trakkin_provider_myanimelist::MyAnimeListAdapter;
use trakkin_provider_sdk::run_provider;

#[tokio::main]
async fn main() -> ExitCode {
    let endpoint = io::read_to_string(UnixStream::connect("endpoint").unwrap()).unwrap();
    run_provider(|_| MyAnimeListAdapter::with_endpoint(&endpoint)).await
}
