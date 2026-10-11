use std::{path::Path, process::Command};

use anyhow::{Context, Result, ensure};

use crate::metadata::{Metadata, providers};

fn build(provider: &str, platforms: &[String], destination: &Path) -> Result<()> {
    let output = format!(
        "type=local,dest={},platform-split={}",
        destination.display(),
        platforms.len() > 1
    );
    let status = Command::new("docker")
        .args(["buildx", "build", "--target", "artifact", "--platform"])
        .arg(platforms.join(","))
        .arg("--output")
        .arg(output)
        .arg("--file")
        .arg(format!("providers/{provider}/Dockerfile"))
        .arg(".")
        .status()
        .context("running Docker Buildx")?;
    ensure!(status.success(), "Docker Buildx failed for {provider}");
    Ok(())
}

pub fn all(names: Vec<String>) -> Result<()> {
    for provider in providers(names)? {
        let metadata = Metadata::source(&provider)?;
        build(
            &provider,
            &metadata.platforms,
            &Path::new("dist").join(provider.as_str()),
        )?;
    }
    Ok(())
}
