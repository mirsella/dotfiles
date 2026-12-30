//! Move Blood Hex and its toolchain to the newest published beta.
use crate::util;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    path::Path,
    process::{Command, Output},
};

const RELEASE: &str = "https://anoma.ly/release/hex/desktop/beta.json";

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Pins {
    version: String,
    rev: String,
    blood_version: String,
    blood_rev: String,
    compiler_sha256: String,
    transcribe_rev: String,
    wgpu_version: String,
    hashes: Hashes,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Hashes {
    src: String,
    blood_packages: String,
    transcribe: String,
    wgpu: String,
}

impl Pins {
    fn write(&self, path: &Path) -> Result<()> {
        std::fs::write(path, format!("{}\n", serde_json::to_string_pretty(self)?))?;
        Ok(())
    }

    /// The pins for a release, with an empty hash for each source that changed.
    fn successor(&self, version: &str, rev: &str, script: &str) -> Result<Self> {
        let blood_rev = assignment(script, "BLOOD_PKG_COMMIT")?;
        let transcribe_rev = assignment(script, "TRANSCRIBE_SOURCE_REF")?;
        let wgpu_version = assignment(script, "WGPU_VER")?;
        let (_, linux) = script
            .split_once("Linux/x86_64)")
            .context("install-toolchain.sh has no Linux/x86_64 case")?;
        let keep = |same: bool, hash: &String| if same { hash.clone() } else { String::new() };
        Ok(Self {
            version: version.into(),
            hashes: Hashes {
                src: keep(rev == self.rev, &self.hashes.src),
                blood_packages: keep(blood_rev == self.blood_rev, &self.hashes.blood_packages),
                transcribe: keep(
                    transcribe_rev == self.transcribe_rev,
                    &self.hashes.transcribe,
                ),
                wgpu: keep(wgpu_version == self.wgpu_version, &self.hashes.wgpu),
            },
            rev: rev.into(),
            blood_version: assignment(script, "BLOOD_VER")?,
            blood_rev,
            compiler_sha256: assignment(linux, "EXPECTED_SHA256")?,
            transcribe_rev,
            wgpu_version,
        })
    }
}

/// The first `NAME="value"` line's value.
fn assignment(script: &str, name: &str) -> Result<String> {
    script
        .lines()
        .find_map(|line| {
            line.trim()
                .strip_prefix(name)?
                .strip_prefix("=\"")?
                .strip_suffix('"')
        })
        .filter(|value| !value.is_empty() && !value.contains('$'))
        .map(str::to_owned)
        .with_context(|| format!("install-toolchain.sh has no literal {name}"))
}

fn get(agent: &ureq::Agent, url: &str) -> Result<String> {
    let mut response = agent
        .get(url)
        .header("User-Agent", "dotfiles-update-packages")
        .call()
        .with_context(|| format!("GET {url}"))?;
    ensure!(
        response.status().is_success(),
        "GET {url}: {}",
        response.status()
    );
    Ok(response.body_mut().read_to_string()?)
}

fn nix_build(attribute: &str) -> Result<Output> {
    Command::new("nix")
        .args(["build", "--no-link", "--no-update-lock-file"])
        .arg(format!(".#{attribute}"))
        .output()
        .context("start nix")
}

/// Nix reports a source's real hash when it builds one that has none.
fn missing_hash(source: &str) -> Result<String> {
    let output = nix_build(&format!("blood-hex.sources.{source}"))?;
    let log = String::from_utf8_lossy(&output.stderr);
    log.lines()
        .find_map(|line| line.trim().strip_prefix("got:"))
        .map(|hash| hash.trim().to_owned())
        .with_context(|| format!("fetch Blood Hex source {source}: {log}"))
}

fn fill_hashes(pins: &mut Pins, path: &Path) -> Result<()> {
    pins.write(path)?;
    for (source, hash) in [
        ("src", &mut pins.hashes.src),
        ("bloodPackages", &mut pins.hashes.blood_packages),
        ("transcribe", &mut pins.hashes.transcribe),
        ("wgpu", &mut pins.hashes.wgpu),
    ] {
        if hash.is_empty() {
            *hash = missing_hash(source)?;
        }
    }
    pins.write(path)?;
    let package = nix_build("blood-hex")?;
    ensure!(
        package.status.success(),
        "Blood Hex does not build with the patch in pkgs/blood-hex; drop the patch if upstream merged it: {}",
        String::from_utf8_lossy(&package.stderr)
    );
    Ok(())
}

/// Run from the repository root: hashes come from the flake's own fetchers.
pub fn run(path: &Path) -> Result<()> {
    let current: Pins = serde_json::from_str(&util::read(path)?)?;
    let agent = util::agent(30);
    let release: Value = serde_json::from_str(&get(&agent, RELEASE)?)?;
    let version = release["release"]["version"]
        .as_str()
        .context("Blood Hex release has no version")?;
    if version == current.version {
        return Ok(());
    }
    // Upstream neither tags betas nor names their commit, so take the newest one
    // on the branch when the release was published.
    let published = release["published_at"]
        .as_str()
        .context("Blood Hex release has no date")?;
    let commits: Value = serde_json::from_str(&get(
        &agent,
        &format!(
            "https://api.github.com/repos/anomalyco/hex/commits?sha=blood&until={published}&per_page=1"
        ),
    )?)?;
    let rev = commits[0]["sha"]
        .as_str()
        .context("no Blood Hex commit before the release")?;
    let script = get(
        &agent,
        &format!(
            "https://raw.githubusercontent.com/anomalyco/hex/{rev}/scripts/install-toolchain.sh"
        ),
    )?;
    let mut next = current.successor(version, rev, &script)?;
    if let Err(error) = fill_hashes(&mut next, path) {
        current.write(path)?;
        return Err(error);
    }
    println!("Blood Hex {} -> {version} ({rev})", current.version);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_linux_pins_and_refetches_only_moved_sources() -> Result<()> {
        let current: Pins = serde_json::from_value(serde_json::json!({
            "version": "1", "rev": "old", "bloodVersion": "0.1", "bloodRev": "old",
            "compilerSha256": "old", "transcribeRev": "same", "wgpuVersion": "same",
            "hashes": {"src": "s", "bloodPackages": "b", "transcribe": "t", "wgpu": "w"}
        }))?;
        let script = r#"
BLOOD_VER="0.2"
BLOOD_PKG_COMMIT="new"
TRANSCRIBE_SOURCE_REF="same"
WGPU_VER="same"
  Darwin/arm64)
    EXPECTED_SHA256="mac"
  Linux/x86_64)
    EXPECTED_SHA256="linux"
"#;
        let next = current.successor("2", "new", script)?;
        assert_eq!(next.compiler_sha256, "linux");
        assert_eq!(
            next.hashes,
            Hashes {
                src: String::new(),
                blood_packages: String::new(),
                transcribe: "t".into(),
                wgpu: "w".into(),
            }
        );
        assert!(current.successor("2", "new", "BLOOD_VER=\"$X\"").is_err());
        Ok(())
    }
}
