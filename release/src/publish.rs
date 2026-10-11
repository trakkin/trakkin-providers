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

pub fn artifact(
    repository: &str,
    dir: &Path,
    metadata: &Metadata,
    revision: &str,
    created_at: &str,
    platform: &str,
) -> Result<String> {
    let annotations = metadata.annotations(revision, created_at)?;
    let annotated = |args: &[&str]| {
        let mut cmd = Command::new("oras");
        cmd.args(args)
            .args(["--plain-http", "--artifact-type", PROVIDER_ARTIFACT_TYPE]);
        for annotation in &annotations {
            cmd.arg("--annotation").arg(annotation);
        }
        cmd
    };
    let work = tempfile::tempdir()?;
    fs::write(work.path().join("provider.json"), &metadata.json)?;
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
    let index = work.path().join("index.json");
    capture(
        annotated(&["manifest", "index", "create"])
            .arg("--output")
            .arg(&index)
            .arg(repository)
            .arg(digest(&descriptor)?),
    )?;
    let descriptor = capture(
        Command::new("oras")
            .args(["manifest", "push", "--descriptor", "--plain-http"])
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
