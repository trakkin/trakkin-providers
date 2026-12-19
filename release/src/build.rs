use std::{
    fs,
    num::NonZeroU16,
    path::Path,
    process::Command,
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};

use crate::{
    capture,
    metadata::{Metadata, providers},
    publish,
};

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
        let metadata = Metadata::source(&provider, None)?;
        build(
            &provider,
            &metadata.platforms,
            &Path::new("dist").join(provider.as_str()),
        )?;
    }
    Ok(())
}

fn wait_for_registry(port: NonZeroU16) -> Result<()> {
    let url = format!("http://127.0.0.1:{port}/v2/");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let response = Command::new("curl")
            .args([
                "--silent",
                "--noproxy",
                "*",
                "--max-time",
                "1",
                "--write-out",
                "\n%{http_code}",
                &url,
            ])
            .output()
            .context("checking the local registry with curl")?;
        if response.status.success() {
            match response.stdout.split(|b| *b == b'\n').next_back() {
                Some(b"200") => return Ok(()),
                Some(b"401" | b"403") => anyhow::bail!("local registry at {url} denied access"),
                _ => {}
            }
        }
        ensure!(
            Instant::now() < deadline,
            "local registry at {url} is not ready; run 'mise run start:registry'"
        );
        thread::sleep(Duration::from_millis(200));
    }
}

pub fn local(port: NonZeroU16, names: Vec<String>) -> Result<()> {
    let names = providers(names)?;
    let platform = capture(Command::new("docker").args([
        "version",
        "--format",
        "{{.Server.Os}}/{{.Server.Arch}}",
    ]))?;
    ensure!(
        matches!(platform.as_str(), "linux/amd64" | "linux/arm64"),
        "unsupported Docker server platform {platform}; use Linux containers"
    );
    let revision = capture(Command::new("git").env("TZ", "UTC").args([
        "show",
        "--no-patch",
        "--date=format-local:%Y-%m-%dT%H:%M:%SZ",
        "--format=%H%n%cd",
        "HEAD",
    ]))?;
    let mut lines = revision.lines();
    let commit = lines.next().context("missing Git commit")?;
    let created = lines.next().context("missing Git timestamp")?;
    let repository = format!("127.0.0.1:{port}/trakkin/trakkin-providers");
    wait_for_registry(port)?;
    println!("Publishing {} provider(s) for {platform}", names.len());
    for provider in names {
        let metadata = Metadata::source(&provider, None)?;
        ensure!(
            metadata.platforms.contains(&platform),
            "provider '{provider}' does not support {platform}"
        );
        let root = Path::new("dist/local").join(&provider);
        let dir = publish::platform_dir(&root, &platform)?;
        for path in dir.ancestors().filter(|p| !p.as_os_str().is_empty()) {
            ensure!(
                !path.is_symlink(),
                "invalid artifact directory {}",
                path.display()
            );
        }
        for name in ["provider", "provider.toml"] {
            let file = dir.join(name);
            if file.is_symlink() || file.try_exists()? {
                fs::remove_file(file)?;
            }
        }
        let platforms = std::slice::from_ref(&platform);
        build(&provider, platforms, &dir)?;
        ensure!(
            fs::read_to_string(publish::packaged_metadata(&dir)?)? == metadata.manifest,
            "packaged metadata differs from providers/{provider}/provider.toml"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            ensure!(
                dir.join("provider").metadata()?.permissions().mode() & 0o111 != 0,
                "non-executable provider build"
            );
        }
        let digest = publish::artifacts(&repository, &root, commit, created, platforms, true)?;
        println!("  {provider} -> {digest}");
    }
    println!("Provider source: http://{repository}");
    Ok(())
}
