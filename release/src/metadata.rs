use std::{collections::BTreeMap, fs, path::Path, process::Command};

use anyhow::{Context, Result, ensure};
use serde_json::Value;
use tempfile::TempDir;
use time::{PrimitiveDateTime, macros::format_description};
use trakkin_provider_release::{ProviderMetadata, SCHEMA};

use crate::capture;

pub struct Metadata {
    pub manifest: String,
    pub json: Vec<u8>,
    pub platforms: Vec<String>,
    pub tags: BTreeMap<String, String>,
    document: Value,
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
        Self::parse(manifest).with_context(|| format!("invalid metadata in {}", path.display()))
    }

    fn parse(manifest: String) -> Result<Self> {
        let fields: toml::Table = toml::from_str(&manifest)?;
        let mut document = serde_json::to_value(&fields)?;
        // A TOML key reorder must not change the digest that users reviewed.
        document.sort_all_objects();
        let mut json = serde_json::to_vec_pretty(&document)?;
        json.push(b'\n');
        let dir = schema()?;
        fs::write(dir.path().join("provider.json"), &json)?;
        capture(Command::new("jsonschema").current_dir(dir.path()).args([
            "validate",
            "--format-assertion",
            "schema.json",
            "provider.json",
        ]))?;

        let provider: ProviderMetadata = fields.try_into()?;
        Ok(Self {
            manifest,
            json,
            tags: provider.tags()?,
            platforms: provider.platforms,
            document,
        })
    }

    pub fn from_release_tag(tag: &str) -> Result<(&str, Self)> {
        let (provider, version) = tag
            .strip_prefix("providers/")
            .and_then(|release| release.split_once("/v"))
            .context("expected providers/<name>/v<version>")?;
        let metadata = Self::source(provider, Some(version))?;
        ensure!(
            metadata.document["id"] == format!("dev.trakkin.{provider}"),
            "provider ID does not match release tag '{tag}'"
        );
        Ok((provider, metadata))
    }

    pub fn source(provider: &str, expected: Option<&str>) -> Result<Self> {
        check_name(provider)?;
        let dir = Path::new("providers").join(provider);
        ensure!(
            dir.join("Dockerfile").is_file(),
            "missing Dockerfile for {provider}"
        );
        let metadata = Self::read(&dir.join("provider.toml"))?;
        let version = metadata.document["version"]
            .as_str()
            .context("missing version")?;
        if let Some(expected) = expected {
            ensure!(
                expected == version,
                "provider version '{version}' does not match release version '{expected}'"
            );
        }
        Ok(metadata)
    }

    pub fn annotations(&self, revision: &str, created: &str) -> Result<Vec<String>> {
        ensure!(
            !revision.is_empty() && !revision.contains(char::is_whitespace),
            "revision is invalid"
        );
        let timestamp = format_description!("[year]-[month]-[day]T[hour]:[minute]:[second]Z");
        ensure!(
            PrimitiveDateTime::parse(created, timestamp).is_ok(),
            "created timestamp must be RFC 3339 UTC"
        );
        let doc = &self.document;
        let mut result = Vec::new();
        let mut image =
            |key: &str, value: &str| result.push(format!("org.opencontainers.image.{key}={value}"));
        image(
            "title",
            doc["name"]
                .as_str()
                .unwrap_or(doc["id"].as_str().context("missing ID")?),
        );
        for (key, field) in [
            ("description", "description"),
            ("version", "version"),
            ("source", "repo"),
            ("url", "homepage"),
            ("documentation", "documentation"),
            ("licenses", "license"),
        ] {
            if let Some(value) = doc[field].as_str() {
                image(key, value);
            }
        }
        if let Some(name) = doc["maintainer"]["name"].as_str() {
            image("vendor", name);
            if let Some(email) = doc["maintainer"]["email"].as_str() {
                image("authors", &format!("{name} <{email}>"));
            } else {
                image("authors", name);
            }
        }
        image("revision", revision);
        image("created", created);
        for (key, value) in doc.as_object().context("expected metadata object")? {
            // Annotations are repeated on the index and every manifest, so an embedded icon stays out.
            if key == "icon" {
                continue;
            }
            let value = match value {
                Value::String(value) => value.clone(),
                other => other.to_string(),
            };
            result.push(format!("dev.trakkin.provider.{key}={value}"));
        }
        Ok(result)
    }
}
