use crate::util;
use anyhow::{Context, Result};
use serde::Deserialize;
use std::collections::BTreeSet;

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Image {
    names: Option<Vec<String>>,
    repo_digests: Option<Vec<String>>,
    containers: u64,
    created: i64,
}

// Podman records repo@sha256:… even when the Nix pin includes a tag.
fn digest(reference: &str) -> Option<(&str, &str)> {
    let (name, hash) = reference.split_once("@sha256:")?;
    let repo = match name.rsplit_once(':') {
        Some((repo, tag)) if !tag.contains('/') => repo,
        _ => name,
    };
    (hash.len() == 64 && hash.bytes().all(|c| c.is_ascii_hexdigit())).then_some((repo, hash))
}

fn obsolete<'a>(images: &'a [Image], pins: &[String], cutoff: i64) -> Result<Vec<&'a str>> {
    let pins = pins
        .iter()
        .map(|pin| digest(pin).context("expected a SHA-256 container pin"))
        .collect::<Result<BTreeSet<_>>>()?;
    // A pin can refer to the multi-platform manifest or the local image.
    let mut deployed = BTreeSet::new();
    let mut old = vec![];
    for image in images {
        let Some(digests) = &image.repo_digests else {
            continue;
        };
        let mut protected = false;
        for pin in digests
            .iter()
            .filter_map(|s| digest(s))
            .filter(|pin| pins.contains(pin))
        {
            protected = true;
            if image.containers != 0 {
                deployed.insert(pin.0);
            }
        }
        if protected || image.containers != 0 || !(1..cutoff).contains(&image.created) {
            continue;
        }
        let Some([name]) = image.names.as_deref() else {
            continue;
        };
        if digests.contains(name)
            && let Some((repo, _)) = digest(name)
        {
            old.push((repo, name.as_str()));
        }
    }
    Ok(old
        .into_iter()
        .filter_map(|(repo, name)| deployed.contains(repo).then_some(name))
        .collect())
}

pub fn run(pins: &[String], apply: bool) -> Result<()> {
    let images: Vec<Image> =
        serde_json::from_str(&util::output("podman", &["images", "--format", "json"])?)?;
    let cutoff = (chrono::Utc::now() - chrono::Duration::days(30)).timestamp();
    for name in obsolete(&images, pins, cutoff)? {
        println!("Superseded Podman image: {name}");
        if apply {
            // Never force removal, delete containers or prune parents.
            util::run("podman", &["image", "rm", "--no-prune", "--", name])?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_obsolete_unused_digests_with_a_deployed_replacement() -> Result<()> {
        let pin = |repo: &str, digit: &str| format!("ghcr.io/{repo}@sha256:{}", digit.repeat(64));
        let current = pin("app", "1");
        let old = pin("app", "2");
        let pins = [pin("app:v2", "1"), pin("idle", "3")];
        let image = |name: String, containers, created| Image {
            names: Some(vec![name.clone()]),
            repo_digests: Some(vec![name]),
            containers,
            created,
        };
        let images = [
            image(current.clone(), 1, 0),
            image(old.clone(), 0, 1),
            image(pin("app", "3"), 1, 0),
            image(pin("app", "4"), 0, 101),
            image(pin("idle", "4"), 0, 1),
            image(pin("other", "5"), 0, 1),
            Image {
                repo_digests: Some(vec![current, pin("app", "6")]),
                ..image(pin("app", "6"), 0, 1)
            },
            Image {
                names: Some(vec![pin("app", "7"), "local:keep".into()]),
                ..image(pin("app", "7"), 0, 1)
            },
        ];
        assert_eq!(obsolete(&images, &pins, 100)?, [old]);
        assert!(obsolete(&images[1..], &pins, 100)?.is_empty());
        Ok(())
    }
}
