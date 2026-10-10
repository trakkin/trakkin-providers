mod metadata;

use std::{path::PathBuf, process::Command};

use anyhow::{Context, Result, ensure};
use clap::Parser;

use metadata::Metadata;

#[derive(Parser)]
#[command(about = "Prepare Trakkin provider releases")]
enum Cli {
    #[command(about = "Check the public schema and each provider's manifest")]
    Check,
    #[command(about = "Validate provider.toml and print its OCI tags and media types")]
    ValidateDocument { path: PathBuf },
}

fn main() -> Result<()> {
    match Cli::parse() {
        Cli::Check => {
            metadata::check_schema()?;
            for path in metadata::manifests()? {
                Metadata::read(&path)?;
            }
        }
        Cli::ValidateDocument { path } => {
            println!("{}", serde_json::to_string(&Metadata::read(&path)?.tags)?);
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
