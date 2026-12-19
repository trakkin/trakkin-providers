mod build;
mod metadata;
mod publish;

use std::{
    io::{self, Write},
    num::NonZeroU16,
    path::PathBuf,
    process::Command,
};

use anyhow::{Context, Result, ensure};
use clap::Parser;

use metadata::Metadata;

#[derive(Parser)]
#[command(about = "Prepare and publish Trakkin provider releases")]
enum Cli {
    #[command(about = "Check the public schema and each provider's manifest")]
    Check,
    #[command(about = "Validate a provider and check its version if supplied")]
    ValidateSource {
        provider: String,
        version: Option<String>,
    },
    #[command(about = "Validate a release tag and print the build plan as JSON")]
    ResolveTag { tag: String },
    #[command(about = "Convert provider.toml to the provider.json file used in the OCI artifact")]
    Render { path: PathBuf },
    #[command(about = "Validate provider.toml and print its OCI tags and media types")]
    ValidateDocument { path: PathBuf },
    #[command(about = "Print OCI annotations for a provider.toml manifest")]
    Annotations {
        path: PathBuf,
        revision: String,
        created_at: String,
    },
    #[command(about = "Build provider binaries in dist/ for each supported Linux platform")]
    Build { providers: Vec<String> },
    #[command(about = "Build for the Docker host and publish to the local registry")]
    PublishLocal {
        #[arg(
            long,
            env = "TRAKKIN_PROVIDERS_DEV_REGISTRY_PORT",
            default_value = "5000"
        )]
        registry_port: NonZeroU16,
        providers: Vec<String>,
    },
    #[command(about = "Publish existing builds and print the OCI index digest")]
    PublishArtifacts {
        #[arg(long, help = "Use plain HTTP for a loopback registry")]
        plain_http: bool,
        repository: String,
        directory: PathBuf,
        revision: String,
        created_at: String,
        #[arg(required = true)]
        platforms: Vec<String>,
    },
}

fn main() -> Result<()> {
    match Cli::parse() {
        Cli::Check => {
            metadata::check_schema()?;
            for provider in metadata::providers(Vec::new())? {
                Metadata::source(&provider, None)?;
            }
        }
        Cli::ValidateSource { provider, version } => {
            Metadata::source(&provider, version.as_deref())?;
        }
        Cli::ResolveTag { tag } => {
            let (provider, metadata) = Metadata::from_release_tag(&tag)?;
            println!(
                "{}",
                serde_json::json!({
                    "provider": provider,
                    "platforms": metadata.platforms
                })
            );
        }
        Cli::Render { path } => io::stdout().write_all(&Metadata::read(&path)?.json)?,
        Cli::ValidateDocument { path } => {
            println!("{}", serde_json::to_string(&Metadata::read(&path)?.tags)?);
        }
        Cli::Annotations {
            path,
            revision,
            created_at,
        } => {
            for annotation in Metadata::read(&path)?.annotations(&revision, &created_at)? {
                println!("{annotation}");
            }
        }
        Cli::Build { providers } => build::all(providers)?,
        Cli::PublishLocal {
            registry_port,
            providers,
        } => build::local(registry_port, providers)?,
        Cli::PublishArtifacts {
            plain_http,
            repository,
            directory,
            revision,
            created_at,
            platforms,
        } => {
            let digest = publish::artifacts(
                &repository,
                &directory,
                &revision,
                &created_at,
                &platforms,
                plain_http,
            )?;
            println!("{digest}");
        }
    }
    Ok(())
}

fn capture(command: &mut Command) -> Result<String> {
    let program = command.get_program().to_string_lossy().into_owned();
    let output = command
        .output()
        .with_context(|| format!("could not run {program} through the current PATH"))?;
    ensure!(
        output.status.success(),
        "{program} failed ({}): {}{}",
        output.status,
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}
