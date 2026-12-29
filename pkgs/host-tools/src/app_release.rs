//! Stable application releases for Predator. A workstation can review a minor
//! upgrade; unattended runs require every patch since the installed version.
use anyhow::{Context, Result, ensure};
use regex::Regex;
use serde_json::Value;

pub type Version = (u64, u64, u64);

pub fn parse(tag: &str) -> Option<Version> {
    let mut parts = tag.strip_prefix('v')?.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    (tag == format!("v{major}.{minor}.{patch}")).then_some((major, minor, patch))
}

pub fn pick(current: Version, releases: &[Value], nightly: bool) -> Result<Option<&str>> {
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
            eprintln!("{tag} needs a reviewed upgrade");
            break;
        }
        if nightly {
            ensure!(
                version.2 - previous.2 == 1,
                "missing or duplicate patch before {tag}"
            );
            let notes = release["body"].as_str().context("missing release notes")?;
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
