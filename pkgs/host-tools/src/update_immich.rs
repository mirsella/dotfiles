//! Shared Immich image resolution for reviewed workstation updates and Predator.
use crate::util;
use anyhow::{Context, Result, ensure};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{fs, path::Path, process::Command};

const OWNER: &str = "immich-app";
const IMAGES: [&str; 2] = ["immich-server", "immich-machine-learning"];

type Version = (u64, u64, u64);

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Pins {
    pub version: String,
    server: String,
    ml: String,
    postgres: String,
    valkey: String,
}

fn valid_digest(value: &str) -> bool {
    value.strip_prefix("sha256:").is_some_and(|s| {
        s.len() == 64
            && s.bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
    })
}

impl Pins {
    pub fn read(path: &Path) -> Result<Self> {
        let pins: Self = serde_json::from_str(&util::read(path)?)?;
        ensure!(parse(&pins.version).is_some(), "invalid Immich version");
        ensure!(
            valid_digest(&pins.server) && valid_digest(&pins.ml),
            "invalid Immich digest"
        );
        for image in [&pins.postgres, &pins.valkey] {
            ensure!(
                image.split_once('@').is_some_and(|(_, d)| valid_digest(d)),
                "invalid sidecar pin: {image}"
            );
        }
        Ok(pins)
    }

    pub fn write(&self, path: &Path) -> Result<()> {
        fs::write(path, format!("{}\n", serde_json::to_string_pretty(self)?))?;
        Ok(())
    }

    pub fn deployed(system: &Path) -> Result<Self> {
        Self::read(&system.join("etc/immich-images.json"))
    }

    pub fn check_successor(&self, next: &Self) -> Result<()> {
        ensure!(
            parse(&next.version) >= parse(&self.version),
            "refusing to downgrade Immich from {} to {}; refresh the tracked pins before deploying",
            self.version,
            next.version
        );
        Ok(())
    }

    pub fn verify_live(&self) -> Result<()> {
        for (container, digest) in [
            ("immich_server", self.server.as_str()),
            ("immich_ml", self.ml.as_str()),
            (
                "immich_postgres",
                self.postgres
                    .split_once('@')
                    .context("unpinned PostgreSQL")?
                    .1,
            ),
            (
                "immich_redis",
                self.valkey.split_once('@').context("unpinned Valkey")?.1,
            ),
        ] {
            let state = util::output(
                "timeout",
                &[
                    "30s",
                    "podman",
                    "container",
                    "inspect",
                    "--format",
                    "{{.ImageDigest}} {{.State.Health.Status}}",
                    container,
                ],
            )?;
            ensure!(
                state.trim() == format!("{digest} healthy"),
                "{container}: expected {digest} healthy, got {state}"
            );
        }
        let response: Value = get(
            &util::agent(10),
            "http://127.0.0.1:2283/api/server/version",
            &[],
        )?
        .body_mut()
        .read_json()?;
        let version = format!(
            "v{}.{}.{}",
            response["major"], response["minor"], response["patch"]
        );
        ensure!(
            version == self.version && response.get("prerelease") == Some(&Value::Null),
            "expected stable Immich {}, got {response}",
            self.version
        );
        Ok(())
    }
}

fn parse(tag: &str) -> Option<Version> {
    let mut parts = tag.strip_prefix('v')?.split('.');
    let version = (
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
    );
    let (a, b, c) = version;
    (tag == format!("v{a}.{b}.{c}")).then_some(version)
}

/// Never leap over an unreviewed patch, including one missing from the release feed.
fn pick(current: Version, releases: &[Value], nightly: bool) -> Result<Option<&str>> {
    let mut newer: Vec<_> = releases
        .iter()
        .filter(|release| release["prerelease"] == false && release["draft"] == false)
        .filter_map(|release| {
            let tag = release["tag_name"].as_str()?;
            Some((parse(tag)?, tag, release))
        })
        .filter(|(version, ..)| *version > current)
        .collect();
    newer.sort_by_key(|r| r.0);
    let warning = Regex::new(
        r"(?i)\b(breaking|incompatible|manual(ly)?|migration(s)?|migrat(e|ing)|action required|required action|before (upgrading|updating)|minimum version)\b",
    )?;
    let mut previous = current;
    let mut selected = None;
    for (version, tag, release) in newer {
        if version.0 != current.0 || (nightly && version.1 != current.1) {
            eprintln!("immich: {tag} needs a reviewed upgrade");
            break;
        }
        if nightly {
            ensure!(
                version.2 - previous.2 == 1,
                "missing or duplicate patch before {tag}"
            );
            let notes = release["body"]
                .as_str()
                .context("missing Immich release notes")?;
            ensure!(
                !notes.trim().is_empty() && !warning.is_match(notes),
                "{tag} has empty notes or a compatibility warning; review manually"
            );
        }
        previous = version;
        selected = Some(tag);
    }
    Ok(selected)
}

fn get(
    agent: &ureq::Agent,
    url: &str,
    headers: &[(&str, &str)],
) -> Result<ureq::http::Response<ureq::Body>> {
    let mut request = agent
        .get(url)
        .header("User-Agent", "dotfiles-update-packages");
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let response = request.call().with_context(|| format!("GET {url}"))?;
    ensure!(
        response.status().is_success(),
        "GET {url}: {}",
        response.status()
    );
    Ok(response)
}

fn digest(agent: &ureq::Agent, image: &str, tag: &str) -> Result<String> {
    let token: Value = get(
        agent,
        &format!("https://ghcr.io/token?scope=repository:{OWNER}/{image}:pull&service=ghcr.io"),
        &[],
    )?
    .body_mut()
    .read_json()?;
    let token = token["token"].as_str().context("ghcr token missing")?;
    let url = format!("https://ghcr.io/v2/{OWNER}/{image}/manifests/{tag}");
    let response = agent
        .head(&url)
        .header("Authorization", format!("Bearer {token}"))
        .header(
            "Accept",
            "application/vnd.oci.image.index.v1+json,application/vnd.docker.distribution.manifest.list.v2+json",
        )
        .call()
        .with_context(|| format!("HEAD {url}"))?;
    ensure!(
        response.status().is_success(),
        "HEAD {url}: {}",
        response.status()
    );
    let digest = response
        .headers()
        .get("Docker-Content-Digest")
        .context("manifest lacks Docker-Content-Digest")?
        .to_str()?;
    ensure!(
        valid_digest(digest),
        "unexpected manifest digest for {image}"
    );
    Ok(digest.to_owned())
}

fn compose(agent: &ureq::Agent, tag: &str) -> Result<Value> {
    let text = get(
        agent,
        &format!("https://github.com/immich-app/immich/releases/download/{tag}/docker-compose.yml"),
        &[],
    )?
    .body_mut()
    .read_to_string()?;
    serde_yaml::from_str(&text).with_context(|| format!("parse Immich {tag} compose file"))
}

fn check_compose(compose: &Value, pins: &mut Pins, nightly: bool) -> Result<()> {
    let services = compose["services"]
        .as_object()
        .context("missing Immich services")?;
    ensure!(services.len() == 4, "unexpected Immich service set");
    for image in IMAGES {
        let expected = format!("ghcr.io/{OWNER}/{image}:${{IMMICH_VERSION:-release}}");
        ensure!(
            compose["services"][image]["image"] == expected,
            "unexpected {image} reference"
        );
    }
    for (name, pin) in [
        ("database", &mut pins.postgres),
        ("redis", &mut pins.valkey),
    ] {
        let reference = compose["services"][name]["image"]
            .as_str()
            .context("missing sidecar")?;
        let (tag, _) = pin.split_once('@').context("unpinned sidecar")?;
        if reference == tag {
            continue; // An upstream tag alone never replaces our digest.
        }
        let (new_tag, digest) = reference.split_once('@').context("sidecar tag changed")?;
        ensure!(
            tag == new_tag && valid_digest(digest),
            "review {name} change to {reference}"
        );
        ensure!(
            !nightly || reference == pin.as_str(),
            "review {name} digest change"
        );
        *pin = reference.to_owned();
    }
    Ok(())
}

fn resolve(current: &Pins, nightly: bool) -> Result<Option<Pins>> {
    let agent = util::agent(60);
    let releases: Vec<Value> = get(
        &agent,
        "https://api.github.com/repos/immich-app/immich/releases?per_page=30",
        &[("Accept", "application/vnd.github+json")],
    )?
    .body_mut()
    .read_json()?;
    let version = parse(&current.version).context("invalid Immich version")?;
    let Some(tag) = pick(version, &releases, nightly)? else {
        eprintln!("immich: keeping {}", current.version);
        return Ok(None);
    };
    let mut next = current.clone();
    let proposed = compose(&agent, tag)?;
    check_compose(&proposed, &mut next, nightly)?;
    if nightly {
        ensure!(
            proposed == compose(&agent, &current.version)?,
            "Immich {tag} changed its Compose file; review manually"
        );
    }
    next.version = tag.to_owned();
    next.server = digest(&agent, IMAGES[0], tag)?;
    next.ml = digest(&agent, IMAGES[1], tag)?;
    eprintln!("immich: {} -> {tag}", current.version);
    Ok(Some(next))
}

pub fn prepare(current: &Pins) -> Result<Option<Pins>> {
    let Some(next) = resolve(current, true)? else {
        return Ok(None);
    };
    current.verify_live()?;
    for (image, digest) in IMAGES.into_iter().zip([&next.server, &next.ml]) {
        let reference = format!("ghcr.io/{OWNER}/{image}@{digest}");
        util::run("timeout", &["10m", "podman", "pull", &reference])?;
    }
    Ok(Some(next))
}

pub fn backup() -> Result<()> {
    let latest = Path::new("/srv/backup/recovery/db/latest");
    let before = fs::read_link(latest)?;
    util::run("systemctl", &["start", "db-backup.service"])?;
    ensure!(
        fs::read_link(latest)? != before,
        "no new database backup was published"
    );
    // Read the whole custom archive with the matching PostgreSQL version. No DB connection.
    let status = Command::new("timeout")
        .args([
            "5m",
            "podman",
            "exec",
            "-i",
            "immich_postgres",
            "pg_restore",
            "--file=/dev/null",
        ])
        .stdin(fs::File::open(latest.join("immich.dump"))?)
        .status()?;
    ensure!(status.success(), "verify Immich archive: {status}");
    Ok(())
}

pub fn run(path: &Path, nightly_preview: bool) -> Result<()> {
    let current = Pins::read(path)?;
    if let Some(next) = resolve(&current, nightly_preview)? {
        if nightly_preview {
            println!("{}", serde_json::to_string_pretty(&next)?);
        } else {
            next.write(path)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn release(tag: &str, prerelease: bool) -> Value {
        json!({ "tag_name": tag, "prerelease": prerelease, "draft": false, "body": "Bug fixes" })
    }

    #[test]
    fn picks_the_newest_stable_release_in_the_current_major() {
        let releases = [
            release("v2.3.0", false),
            release("v2.4.0-rc1", true),
            release("v2.2.9", false),
            release("v3.0.0", false),
        ];
        assert_eq!(pick((2, 2, 1), &releases, false).unwrap(), Some("v2.3.0"));
        assert_eq!(pick((2, 3, 0), &releases, false).unwrap(), None);
        assert_eq!(pick((3, 0, 0), &releases, false).unwrap(), None);
        assert_eq!(pick((2, 2, 8), &releases, true).unwrap(), Some("v2.2.9"));
        assert_eq!(pick((2, 2, 9), &releases, true).unwrap(), None);
    }

    #[test]
    fn nightly_needs_a_complete_chain_of_stable_patches_without_warnings() {
        let current = (4, 0, 1);
        let mut releases = [
            release("v4.0.3", false),
            release("v4.0.2", false),
            release("v4.0.4", true),
            release("v4.0.4-rc.1", false),
            release("v4.0.5", false),
            release("v4.1.0", false),
        ];
        releases[4]["draft"] = json!(true);
        assert_eq!(pick(current, &releases, true).unwrap(), Some("v4.0.3"));
        assert!(pick(current, &releases[..1], true).is_err());
        for warning in [
            "",
            "Breaking change",
            "Migration guide",
            "Action required",
            "Manual step",
        ] {
            releases[1]["body"] = json!(warning);
            assert!(pick(current, &releases, true).is_err());
        }
        assert!(parse("v4.0.+2").is_none());
        assert!(!valid_digest(&format!("sha256:{}!", "a".repeat(63))));
    }

    fn fixture() -> Pins {
        let digest = format!("sha256:{}", "a".repeat(64));
        Pins {
            version: "v4.0.2".into(),
            server: digest.clone(),
            ml: digest.clone(),
            postgres: format!("ghcr.io/immich-app/postgres:19@{digest}"),
            valkey: format!("docker.io/valkey/valkey:9@{digest}"),
        }
    }

    #[test]
    fn later_deploys_cannot_revert_an_unattended_patch() -> Result<()> {
        let dir = tempfile::tempdir()?;
        fs::create_dir(dir.path().join("etc"))?;
        let current = fixture();
        current.write(&dir.path().join("etc/immich-images.json"))?;
        let mut next = Pins::deployed(dir.path())?;
        assert_eq!(current, next);
        current.check_successor(&next)?;
        next.version = "v4.0.1".into();
        assert!(current.check_successor(&next).is_err());
        next.version = "v4.0.10".into();
        current.check_successor(&next)
    }

    #[test]
    fn only_a_reviewed_update_can_change_a_sidecar_digest() -> Result<()> {
        let mut pins = fixture();
        let mut compose = json!({"services": {
            "immich-server": {"image": "ghcr.io/immich-app/immich-server:${IMMICH_VERSION:-release}"},
            "immich-machine-learning": {"image": "ghcr.io/immich-app/immich-machine-learning:${IMMICH_VERSION:-release}"},
            "database": {"image": "ghcr.io/immich-app/postgres:19"},
            "redis": {"image": pins.valkey}
        }});
        check_compose(&compose, &mut pins, true)?;
        assert_eq!(pins, fixture());
        let updated = format!("docker.io/valkey/valkey:9@sha256:{}", "b".repeat(64));
        compose["services"]["redis"]["image"] = json!(updated);
        assert!(check_compose(&compose, &mut pins, true).is_err());
        check_compose(&compose, &mut pins, false)?;
        assert_eq!(pins.valkey, updated);
        compose["services"]["database"]["image"] = json!("ghcr.io/immich-app/postgres:20");
        assert!(check_compose(&compose, &mut pins, false).is_err());
        compose["services"]["database"] = Value::Null;
        assert!(check_compose(&compose, &mut pins, true).is_err());
        Ok(())
    }
}
