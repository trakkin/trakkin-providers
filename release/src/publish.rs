use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result, ensure};
use serde_json::Value;
use trakkin_provider_release::{
    PROVIDER_ARTIFACT_TYPE, PROVIDER_BINARY_MEDIA_TYPE, PROVIDER_METADATA_MEDIA_TYPE,
};

use crate::{capture, metadata::Metadata};

pub fn platform_dir(root: &Path, platform: &str) -> Result<PathBuf> {
    ensure!(
        matches!(platform, "linux/amd64" | "linux/arm64"),
        "invalid platform '{platform}'"
    );
    Ok(root.join(platform.replace('/', "_")))
}

pub fn packaged_metadata(dir: &Path) -> Result<PathBuf> {
    ensure!(
        dir.symlink_metadata()?.is_dir(),
        "invalid platform directory {}",
        dir.display()
    );
    for name in ["provider", "provider.toml"] {
        let path = dir.join(name);
        ensure!(
            path.symlink_metadata()
                .is_ok_and(|m| m.is_file() && m.len() > 0),
            "missing or invalid {}",
            path.display()
        );
    }
    Ok(dir.join("provider.toml"))
}

fn digest(value: &str) -> Result<&str> {
    ensure!(
        value
            .strip_prefix("sha256:")
            .is_some_and(|hex| hex.len() == 64
                && hex
                    .bytes()
                    .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))),
        "invalid digest returned by ORAS"
    );
    Ok(value)
}

pub fn artifacts(
    repository: &str,
    directory: &Path,
    revision: &str,
    created_at: &str,
    platforms: &[String],
    plain_http: bool,
) -> Result<String> {
    ensure!(
        !repository.starts_with('-') && !repository.contains(char::is_whitespace),
        "invalid repository"
    );
    if plain_http {
        let (host, _) = repository
            .split_once('/')
            .context("missing registry repository")?;
        let (address, port) = host
            .rsplit_once(':')
            .context("expected a loopback registry port")?;
        ensure!(
            matches!(address, "127.0.0.1" | "localhost" | "[::1]")
                && port.parse::<u16>().is_ok_and(|p| p > 0),
            "plain HTTP requires a loopback registry"
        );
    }
    let mut directories = Vec::new();
    for platform in platforms {
        let dir = platform_dir(directory, platform)?;
        ensure!(
            !directories.contains(&dir),
            "duplicate platform '{platform}'"
        );
        directories.push(dir);
    }
    let first = directories.first().context("missing platform")?;
    let metadata = Metadata::read(&packaged_metadata(first)?)?;
    if !plain_http {
        ensure!(
            platforms.len() == metadata.platforms.len(),
            "release build does not include every declared platform"
        );
    }
    for (platform, dir) in platforms.iter().zip(&directories) {
        ensure!(
            metadata.platforms.contains(platform),
            "unsupported platform '{platform}'"
        );
        ensure!(
            fs::read_to_string(packaged_metadata(dir)?)? == metadata.manifest,
            "metadata mismatch for {platform}"
        );
    }
    let annotations = metadata.annotations(revision, created_at)?;
    let oras = |args: &[&str]| {
        let mut cmd = Command::new("oras");
        cmd.args(args);
        if plain_http {
            cmd.arg("--plain-http");
        }
        cmd
    };
    let annotated = |args: &[&str]| {
        let mut cmd = oras(args);
        cmd.args(["--artifact-type", PROVIDER_ARTIFACT_TYPE]);
        for annotation in &annotations {
            cmd.arg("--annotation").arg(annotation);
        }
        cmd
    };
    let work = tempfile::tempdir()?;
    fs::write(work.path().join("provider.json"), &metadata.json)?;
    let mut refs = Vec::new();
    for (platform, dir) in platforms.iter().zip(directories) {
        fs::copy(dir.join("provider"), work.path().join("provider"))?;
        let descriptor = capture(
            annotated(&["push"])
                .current_dir(work.path())
                .args([
                    "--format",
                    "go-template={{.digest}}",
                    "--artifact-platform",
                    platform,
                ])
                .arg(format!("{repository}:{}", metadata.tags[platform]))
                .arg(format!("provider.json:{PROVIDER_METADATA_MEDIA_TYPE}"))
                .arg(format!("provider:{PROVIDER_BINARY_MEDIA_TYPE}")),
        )?;
        refs.push(digest(&descriptor)?.to_owned());
    }
    let index = work.path().join("index.json");
    capture(
        annotated(&["manifest", "index", "create"])
            .arg("--output")
            .arg(&index)
            .arg(repository)
            .args(refs),
    )?;
    let descriptor = capture(
        oras(&["manifest", "push", "--descriptor"])
            .arg(format!("{repository}:{}", metadata.tags["release"]))
            .arg(index),
    )?;
    let descriptor: Value = serde_json::from_str(&descriptor)?;
    Ok(digest(
        descriptor["digest"]
            .as_str()
            .context("missing pushed index digest")?,
    )?
    .to_owned())
}
