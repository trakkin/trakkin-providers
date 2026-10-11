use std::{collections::BTreeMap, fs, path::Path, process::Command};

use anyhow::{Context, Result, ensure};
use tempfile::TempDir;
use trakkin_provider_release::{ProviderMetadata, SCHEMA};

use crate::capture;

pub struct Metadata {
    pub platforms: Vec<String>,
    pub tags: BTreeMap<String, String>,
}

fn schema() -> Result<TempDir> {
    let dir = tempfile::tempdir()?;
    fs::write(dir.path().join("schema.json"), SCHEMA)?;
    Ok(dir)
}

pub fn check_schema() -> Result<()> {
    let dir = schema()?;
    let path = dir.path().join("schema.json");
    capture(Command::new("jsonschema").arg("metaschema").arg(&path))?;
    capture(
        Command::new("jsonschema")
            .args(["lint", "--exclude", "simple_properties_identifiers"])
            .arg(path),
    )?;
    Ok(())
}

fn check_name(provider: &str) -> Result<()> {
    ensure!(
        provider.split('-').all(|part| !part.is_empty()
            && part
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())),
        "invalid provider directory name '{provider}'"
    );
    Ok(())
}

pub fn providers(mut names: Vec<String>) -> Result<Vec<String>> {
    if names.is_empty() {
        for entry in fs::read_dir("providers")? {
            let entry = entry?;
            if entry.path().join("provider.toml").is_file() {
                names.push(
                    entry
                        .file_name()
                        .into_string()
                        .map_err(|_| anyhow::anyhow!("invalid provider directory name"))?,
                );
            }
        }
    }
    ensure!(!names.is_empty(), "no providers were found");
    names.iter().try_for_each(|name| check_name(name))?;
    names.sort();
    names.dedup();
    Ok(names)
}

impl Metadata {
    pub fn read(path: &Path) -> Result<Self> {
        let manifest =
            fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        Self::parse(&manifest).with_context(|| format!("invalid metadata in {}", path.display()))
    }

    fn parse(manifest: &str) -> Result<Self> {
        let fields: toml::Table = toml::from_str(manifest)?;
        let dir = schema()?;
        fs::write(
            dir.path().join("provider.json"),
            serde_json::to_vec(&fields)?,
        )?;
        capture(Command::new("jsonschema").current_dir(dir.path()).args([
            "validate",
            "--format-assertion",
            "schema.json",
            "provider.json",
        ]))?;

        let provider: ProviderMetadata = fields.try_into()?;
        Ok(Self {
            tags: provider.tags()?,
            platforms: provider.platforms,
        })
    }

    pub fn source(provider: &str) -> Result<Self> {
        check_name(provider)?;
        let dir = Path::new("providers").join(provider);
        ensure!(
            dir.join("Dockerfile").is_file(),
            "missing Dockerfile for {provider}"
        );
        Self::read(&dir.join("provider.toml"))
    }
}
