use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result, ensure};
use tempfile::TempDir;
use trakkin_provider_release::{ProviderMetadata, SCHEMA};

use crate::capture;

pub struct Metadata {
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

pub fn manifests() -> Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for entry in fs::read_dir("providers")? {
        let path = entry?.path().join("provider.toml");
        if path.is_file() {
            paths.push(path);
        }
    }
    ensure!(!paths.is_empty(), "no providers were found");
    paths.sort();
    Ok(paths)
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
        })
    }
}
