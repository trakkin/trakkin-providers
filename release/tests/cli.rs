use std::{fs, path::Path, process::Command};

use serde_json::{Value, json};
use tempfile::tempdir;
use trakkin_provider_release::PARITY;

const PLEX: &str = include_str!("../../providers/plex/provider.toml");

fn run(root: &Path, args: &[&str]) -> Result<String, String> {
    let output = Command::new(env!("CARGO_BIN_EXE_trakkin-providers"))
        .current_dir(root)
        .args(args)
        .output()
        .unwrap();
    if output.status.success() {
        Ok(String::from_utf8(output.stdout).unwrap())
    } else {
        assert!(output.stdout.is_empty());
        Err(String::from_utf8(output.stderr).unwrap())
    }
}

fn rejects(root: &Path, args: &[&str], reason: &str) {
    let error = run(root, args).unwrap_err();
    assert!(error.contains(reason), "{args:?}: {error}");
}

#[test]
fn public_contract_parity() {
    let dir = tempdir().unwrap();
    let suite: Value = serde_json::from_str(PARITY).unwrap();
    for case in suite["cases"].as_array().unwrap() {
        let mut doc = suite["base"].clone();
        for (key, value) in case["patch"].as_object().unwrap() {
            doc[key] = value.clone();
        }
        fs::write(
            dir.path().join("provider.toml"),
            toml::to_string(&doc).unwrap(),
        )
        .unwrap();
        let result = run(dir.path(), &["validate-document", "provider.toml"]);
        assert_eq!(
            result.is_ok(),
            case["valid"],
            "{}: {result:?}",
            case["name"]
        );
    }
}

#[test]
fn release_tags_require_a_complete_manifest() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let mut doc: Value = toml::from_str(PLEX).unwrap();
    let check = ["validate-document", "provider data.toml"];
    let write =
        |doc: &Value| fs::write(root.join(check[1]), toml::to_string(doc).unwrap()).unwrap();
    write(&doc);
    let tags: Value = serde_json::from_str(&run(root, &check).unwrap()).unwrap();
    let version = doc["version"].as_str().unwrap();
    assert_eq!(tags["release"], format!("dev.trakkin.plex_v{version}"));
    assert_eq!(
        tags["linux/amd64"],
        format!("dev.trakkin.plex_platform_linux-amd64_v{version}")
    );
    doc.as_object_mut().unwrap().remove("protocol");
    write(&doc);
    rejects(root, &check, "protocol");
    doc["protocol"] = json!("1.0");
    doc["homepage"] = json!("ftp://example.invalid/");
    write(&doc);
    rejects(root, &check, "https://");
    doc["homepage"] = json!("https://example.invalid/");
    doc["id"] = json!("a".repeat(257));
    write(&doc);
    rejects(root, &check, "256");
}

#[test]
fn sources_need_a_dockerfile() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let source = root.join("providers/example");
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("provider.toml"), PLEX).unwrap();
    fs::write(source.join("Dockerfile"), "FROM scratch AS artifact\n").unwrap();
    run(root, &["check"]).unwrap();
    fs::remove_file(source.join("Dockerfile")).unwrap();
    rejects(root, &["check"], "missing Dockerfile");
}

#[test]
fn invalid_names_fail_before_building() {
    let dir = tempdir().unwrap();
    rejects(
        dir.path(),
        &["build", "../plex"],
        "invalid provider directory",
    );
}
