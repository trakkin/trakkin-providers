use std::{fs, path::Path, process::Command};

use serde_json::{Value, json};
use tempfile::tempdir;
use trakkin_provider_release::PARITY;

const PLEX: &str = include_str!("../../providers/plex/provider.toml");
const CREATED: &str = "2026-12-05T00:00:00Z";

fn run(root: &Path, args: &[&str]) -> Result<String, String> {
    let output = Command::new(env!("CARGO_BIN_EXE_trakkin-providers"))
        .current_dir(root)
        .env_remove("TRAKKIN_PROVIDERS_DEV_REGISTRY_PORT")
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
fn manifest_formatting_does_not_change_the_oci_layer() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let path = root.join("provider.toml");
    let args = ["render", "provider.toml"];
    let manifest = r#"schema = "trakkin.provider/v1"
id = "books.example"
version = "1.2.3"
protocol = "1.0"
platforms = ["linux/amd64", "linux/arm64"]

[maintainer]
name = "Example"
"#;
    fs::write(&path, manifest).unwrap();
    let expected = run(root, &args).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&expected).unwrap(),
        toml::from_str::<Value>(manifest).unwrap()
    );
    let reordered = r#"# Example
maintainer = { name = "Example" }
id = 'books.example'
schema = 'trakkin.provider/v1'
protocol = "1.0"
platforms = ["linux/amd64", "linux/arm64"]
version = '1.2.3'
"#;
    fs::write(&path, reordered.replace('\n', "\r\n")).unwrap();
    assert_eq!(run(root, &args).unwrap(), expected);
    fs::write(&path, expected).unwrap();
    rejects(root, &args, "invalid metadata");
    fs::write(
        &path,
        manifest.replace("protocol = \"1.0\"", "protocol = nan"),
    )
    .unwrap();
    rejects(root, &args, "protocol");
    fs::write(&path, format!("version = '0.0.1'\n{manifest}")).unwrap();
    rejects(root, &args, "duplicate key");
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
fn release_tags_bind_the_provider_directory_id_version_and_declared_platforms() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let source = root.join("providers/new-provider");
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("Dockerfile"), "FROM scratch AS artifact\n").unwrap();
    let manifest = source.join("provider.toml");
    let doc = r#"schema = "trakkin.provider/v1"
id = "dev.trakkin.new-provider"
version = "1.2.3-rc.1"
protocol = "1.0"
platforms = ["linux/arm64"]
"#;
    fs::write(&manifest, doc).unwrap();
    let args = ["resolve-tag", "--", "providers/new-provider/v1.2.3-rc.1"];
    let plan: Value = serde_json::from_str(&run(root, &args).unwrap()).unwrap();
    assert_eq!(plan["provider"], "new-provider");
    assert_eq!(plan["platforms"], json!(["linux/arm64"]));
    for (tag, reason) in [
        ("new-provider/v1.2.3-rc.1", "expected providers/"),
        ("providers/../v1.2.3", "invalid provider directory"),
        ("providers/missing/v1.2.3", "missing Dockerfile"),
        (
            "providers/new-provider/v1.2.3",
            "does not match release version",
        ),
    ] {
        rejects(root, &["resolve-tag", "--", tag], reason);
    }
    fs::write(
        manifest,
        doc.replace("dev.trakkin.new-provider", "dev.trakkin.other"),
    )
    .unwrap();
    rejects(root, &args, "provider ID does not match");
}

#[test]
fn sources_need_a_dockerfile_and_the_released_version() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let source = root.join("providers/example");
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("provider.toml"), PLEX).unwrap();
    fs::write(source.join("Dockerfile"), "FROM scratch AS artifact\n").unwrap();
    let doc: Value = toml::from_str(PLEX).unwrap();
    run(
        root,
        &[
            "validate-source",
            "--",
            "example",
            doc["version"].as_str().unwrap(),
        ],
    )
    .unwrap();
    run(root, &["check"]).unwrap();
    for version in ["wrong", "--help"] {
        rejects(
            root,
            &["validate-source", "--", "example", version],
            "does not match release version",
        );
    }
    rejects(
        root,
        &["validate-source", "../example"],
        "invalid provider directory",
    );
    fs::remove_file(source.join("Dockerfile")).unwrap();
    rejects(root, &["check"], "missing Dockerfile");
}

#[test]
fn annotations_preserve_metadata_and_require_utc() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("provider.toml"), PLEX).unwrap();
    let args = ["annotations", "provider.toml", "test-revision", CREATED];
    let out = run(root, &args).unwrap();
    for expected in [
        "org.opencontainers.image.revision=test-revision",
        "org.opencontainers.image.created=2026-12-05T00:00:00Z",
        "dev.trakkin.provider.schema=trakkin.provider/v1",
        "dev.trakkin.provider.id=dev.trakkin.plex",
        "dev.trakkin.provider.platforms=[\"linux/amd64\",\"linux/arm64\"]",
    ] {
        assert!(
            out.lines().any(|line| line == expected),
            "{expected}: {out}"
        );
    }
    assert!(!out.contains("dev.trakkin.provider.icon"));
    rejects(
        root,
        &[args[0], args[1], "bad revision", CREATED],
        "revision is invalid",
    );
    rejects(
        root,
        &[args[0], args[1], "rev", "2026-12-05T00:00:00+02:00"],
        "timestamp",
    );
}

#[test]
fn invalid_releases_fail_before_registry_access() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    for arch in ["linux_amd64", "linux_arm64"] {
        let package = root.join(arch);
        fs::create_dir(&package).unwrap();
        fs::write(package.join("provider"), "fixture").unwrap();
        fs::write(package.join("provider.toml"), PLEX).unwrap();
    }
    let args = [
        "publish-artifacts",
        "127.0.0.1:1/test/providers",
        ".",
        "test-revision",
        CREATED,
        "linux/amd64",
        "linux/arm64",
    ];
    rejects(root, &args[..6], "does not include every declared platform");
    let mut invalid = args;
    invalid[6] = args[5];
    rejects(root, &invalid, "duplicate platform");
    invalid[6] = "../other";
    rejects(root, &invalid, "invalid platform");
    rejects(
        root,
        &[
            args[0],
            "--plain-http",
            "example.invalid:5000/providers",
            ".",
            args[3],
            CREATED,
            args[5],
        ],
        "loopback",
    );
    let other = root.join("linux_arm64");
    fs::write(other.join("provider.toml"), format!("{PLEX}\n")).unwrap();
    rejects(root, &args, "metadata mismatch");
    fs::write(other.join("provider.toml"), PLEX).unwrap();
    fs::write(other.join("provider"), "").unwrap();
    rejects(root, &args, "missing or invalid");
    #[cfg(unix)]
    {
        fs::remove_file(other.join("provider")).unwrap();
        std::os::unix::fs::symlink("provider.toml", other.join("provider")).unwrap();
        rejects(root, &args, "missing or invalid");
    }
}

#[test]
fn invalid_local_parameters_fail_before_building() {
    let dir = tempdir().unwrap();
    for port in ["0", "65536", "abc"] {
        rejects(
            dir.path(),
            &["publish-local", "--registry-port", port],
            "registry-port",
        );
    }
    rejects(
        dir.path(),
        &["publish-local", "../plex"],
        "invalid provider directory",
    );
    rejects(
        dir.path(),
        &["build", "../plex"],
        "invalid provider directory",
    );
}
