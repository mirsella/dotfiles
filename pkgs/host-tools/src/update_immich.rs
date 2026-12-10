//! Bump the Immich container pin to the newest stable release in its major.
use anyhow::{Context, Result, ensure};
use regex::Regex;
use serde_json::Value;
use std::{fs, path::Path};

const OWNER: &str = "immich-app";
const IMAGES: [&str; 2] = ["immich-server", "immich-machine-learning"];

type Version = (u64, u64, u64);

fn parse(tag: &str) -> Option<Version> {
    let captures = Regex::new(r"^v(\d+)\.(\d+)\.(\d+)$")
        .expect("static regex")
        .captures(tag)?;
    let part = |index: usize| captures[index].parse::<u64>().ok();
    Some((part(1)?, part(2)?, part(3)?))
}

/// The newest stable release in the current major, else a newer major to report.
fn pick(current: Version, releases: &[Value]) -> (Option<String>, Option<String>) {
    let mut newer: Vec<(Version, &str)> = releases
        .iter()
        .filter(|release| release["prerelease"] == false && release["draft"] == false)
        .filter_map(|release| {
            let tag = release["tag_name"].as_str()?;
            parse(tag).map(|version| (version, tag))
        })
        .filter(|(version, _)| *version > current)
        .collect();
    newer.sort();
    let same_major = newer
        .iter()
        .rev()
        .find(|(version, _)| version.0 == current.0);
    match same_major {
        Some((_, tag)) => (Some(tag.to_string()), None),
        None => (None, newer.last().map(|(_, tag)| tag.to_string())),
    }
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
    Ok(response
        .headers()
        .get("Docker-Content-Digest")
        .context("manifest lacks Docker-Content-Digest")?
        .to_str()?
        .to_string())
}

fn replace_once(text: &str, pattern: &str, replacement: &str) -> Result<String> {
    let regex = Regex::new(pattern)?;
    ensure!(
        regex.find_iter(text).count() == 1,
        "expected exactly one match for {pattern}"
    );
    Ok(regex.replace(text, replacement).into_owned())
}

/// Move the module's sidecar digests to the ones a release pins. A sidecar
/// whose tag changed (a new Postgres or Valkey major) needs a manual review.
fn pin_sidecars(compose: &str, module: &str) -> Result<String> {
    let pins = Regex::new(&format!(
        r"image:\s+((?:ghcr\.io/{OWNER}/postgres|docker\.io/valkey/valkey):[^@\s]+)(?:@(sha256:[0-9a-f]{{64}}))?"
    ))
    .expect("static regex");
    let mut updated = module.to_string();
    for captures in pins.captures_iter(compose) {
        let image = &captures[1];
        ensure!(
            updated.contains(&format!("{image}@")),
            "the release pins {image}, which the module does not use; update it by hand"
        );
        let Some(digest) = captures.get(2).map(|digest| digest.as_str()) else {
            continue;
        };
        updated = replace_once(
            &updated,
            &format!(r"({}@)sha256:[0-9a-f]{{64}}", regex::escape(image)),
            &format!("${{1}}{digest}"),
        )?;
    }
    Ok(updated)
}

pub fn run(module: &Path) -> Result<()> {
    let text = crate::util::read(module)?;
    let current_tag = Regex::new(r#"version = "([^"]+)";"#)?
        .captures(&text)
        .map(|captures| captures[1].to_string())
        .context("no version in the Immich module")?;
    let current = parse(&current_tag).context("Immich version is not vX.Y.Z")?;
    let agent = crate::util::agent(60);
    let releases: Vec<Value> = get(
        &agent,
        "https://api.github.com/repos/immich-app/immich/releases?per_page=30",
        &[("Accept", "application/vnd.github+json")],
    )?
    .body_mut()
    .read_json()?;
    let tag = match pick(current, &releases) {
        (Some(tag), _) => tag,
        (None, Some(major)) => {
            eprintln!("immich: holding {current_tag}, newer major {major} needs a manual bump");
            return Ok(());
        }
        (None, None) => {
            println!("immich: {current_tag} is up to date");
            return Ok(());
        }
    };
    let compose = get(
        &agent,
        &format!("https://github.com/immich-app/immich/releases/download/{tag}/docker-compose.yml"),
        &[],
    )?
    .body_mut()
    .read_to_string()?;
    let updated =
        pin_sidecars(&compose, &text).with_context(|| format!("{tag} in {}", module.display()))?;
    let mut updated = replace_once(
        &updated,
        r#"(version = ")[^"]+(";)"#,
        &format!("${{1}}{tag}${{2}}"),
    )?;
    for image in IMAGES {
        updated = replace_once(
            &updated,
            &format!(r"(ghcr\.io/{OWNER}/{image}:\$\{{version\}}@)sha256:[0-9a-f]{{64}}"),
            &format!("${{1}}{}", digest(&agent, image, &tag)?),
        )?;
    }
    fs::write(module, updated)?;
    println!("immich: {current_tag} -> {tag}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn release(tag: &str, prerelease: bool) -> Value {
        json!({ "tag_name": tag, "prerelease": prerelease, "draft": false })
    }

    #[test]
    fn picks_the_newest_stable_release_in_the_current_major() {
        let releases = [
            release("v2.3.0", false),
            release("v2.4.0-rc1", true),
            release("v2.2.9", false),
            release("v3.0.0", false),
        ];
        assert_eq!(pick((2, 2, 1), &releases), (Some("v2.3.0".into()), None));
        assert_eq!(pick((2, 3, 0), &releases), (None, Some("v3.0.0".into())));
        assert_eq!(pick((3, 0, 0), &releases), (None, None));
    }

    #[test]
    fn rewrites_the_version_and_sidecar_digests() {
        let old = "a".repeat(64);
        let new = "b".repeat(64);
        let module =
            format!("version = \"v2.2.1\";\nimage = \"docker.io/valkey/valkey:9@sha256:{old}\";");
        let updated = replace_once(&module, r#"(version = ")[^"]+(";)"#, "${1}v2.3.0${2}").unwrap();
        assert!(updated.starts_with(r#"version = "v2.3.0";"#));
        assert!(replace_once(&module, "sha256", "x").is_ok());
        assert!(replace_once(&module, "a", "x").is_err());
        let compose = format!("image: docker.io/valkey/valkey:9@sha256:{new}\n");
        assert_eq!(
            pin_sidecars(&compose, &module).unwrap(),
            module.replace(&old, &new)
        );
        let major = format!("image: docker.io/valkey/valkey:10@sha256:{new}\n");
        assert!(pin_sidecars(&major, &module).is_err());
        let unpinned = "image: docker.io/valkey/valkey:9\n";
        assert_eq!(pin_sidecars(unpinned, &module).unwrap(), module);
        assert!(pin_sidecars("image: docker.io/valkey/valkey:10\n", &module).is_err());
    }
}
