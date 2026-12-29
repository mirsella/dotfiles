//! Stable application releases for Predator. A workstation can review a minor
//! upgrade; unattended runs require every patch since the installed version.
use crate::util;
use anyhow::{Context, Result, ensure};
use regex::Regex;
use serde_json::Value;
use std::path::Path;

#[derive(Clone, Copy)]
pub struct App {
    pub name: &'static str,
    pub repo: &'static str,
}

pub const HERMES: App = App {
    name: "Hermes",
    repo: "NousResearch/hermes-agent",
};
pub const IMMICH: App = App {
    name: "Immich",
    repo: "immich-app/immich",
};

impl App {
    pub fn check(
        self,
        agent: &ureq::Agent,
        current: Version,
        nightly: bool,
    ) -> Result<Plan<String>> {
        let mut response = agent
            .get(format!(
                "https://api.github.com/repos/{}/releases?per_page=100",
                self.repo
            ))
            .header("Accept", "application/vnd.github+json")
            .header("User-Agent", "dotfiles-update-packages")
            .call()
            .with_context(|| format!("fetch {} releases", self.name))?;
        ensure!(
            response.status().is_success(),
            "GitHub release lookup returned HTTP {}",
            response.status()
        );
        let releases: Vec<Value> = response.body_mut().read_json()?;
        pick(current, &releases, nightly)
    }
}

pub type Version = (u64, u64, u64);

pub fn parse(tag: &str) -> Option<Version> {
    let mut parts = tag.strip_prefix('v')?.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    (tag == format!("v{major}.{minor}.{patch}")).then_some((major, minor, patch))
}

pub struct HermesRelease {
    pub tag: String,
    pub version: Version,
    pub revision: String,
}

impl HermesRelease {
    pub fn deployed(system: &Path) -> Result<Self> {
        let tag = util::read(system.join("etc/hermes-release-tag"))?
            .trim()
            .to_owned();
        let version = parse(&tag)
            .with_context(|| format!("invalid Hermes release tag in {}", system.display()))?;
        let revision = util::read(system.join("etc/hermes-release-revision"))?
            .trim()
            .to_owned();
        ensure!(
            revision.len() == 40 && revision.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid Hermes release revision in {}",
            system.display()
        );
        Ok(Self {
            tag,
            version,
            revision,
        })
    }

    pub fn check_successor(&self, next: &Self) -> Result<()> {
        ensure!(
            next.version >= self.version,
            "refusing to downgrade Hermes from {} to {}; refresh the hermes-agent pin before deploying",
            self.tag,
            next.tag
        );
        ensure!(
            next.version != self.version || self.revision == next.revision,
            "Hermes {} points to a different revision; review the hermes-agent pin before deploying",
            self.tag
        );
        Ok(())
    }
}

/// A pending minor/major review can coexist with a safe patch on the current line.
#[derive(Debug)]
pub struct Plan<T> {
    pub update: Option<T>,
    pub review: Option<Review>,
}

#[derive(Debug)]
pub enum Review {
    NewSeries(String),
    Blocked { tag: String, reason: String },
}

impl Review {
    pub fn details(&self) -> (&str, &str) {
        match self {
            Self::NewSeries(tag) => (tag, "Minor and major releases require manual review."),
            Self::Blocked { tag, reason } => (tag, reason),
        }
    }
}

impl<T> Plan<T> {
    pub fn blocked(tag: &str, reason: impl Into<String>) -> Self {
        Self {
            update: None,
            review: Some(Review::Blocked {
                tag: tag.to_owned(),
                reason: reason.into(),
            }),
        }
    }
}

fn pick(current: Version, releases: &[Value], nightly: bool) -> Result<Plan<String>> {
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
    let mut plan = Plan {
        update: None,
        review: None,
    };
    for (version, tag, release) in newer {
        if version.0 != current.0 || (nightly && version.1 != current.1) {
            plan.review = Some(Review::NewSeries(tag.to_owned()));
            break;
        }
        if nightly {
            if version.2 - previous.2 != 1 {
                return Ok(Plan::blocked(
                    tag,
                    "Missing or duplicate patch in the release history.",
                ));
            }
            let notes = release["body"].as_str().unwrap_or_default();
            if notes.trim().is_empty() || warning.is_match(notes) {
                return Ok(Plan::blocked(
                    tag,
                    "Missing release notes or a compatibility warning.",
                ));
            }
        }
        previous = version;
        plan.update = Some(tag.to_owned());
    }
    Ok(plan)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn release(tag: &str) -> Value {
        json!({ "tag_name": tag, "prerelease": false, "draft": false, "body": "Bug fixes" })
    }

    #[test]
    fn manual_minor_updates_and_nightly_patches_report_the_first_series_needing_review()
    -> Result<()> {
        let releases = [release("v2.3.0"), release("v2.2.9"), release("v3.0.0")];
        for (current, nightly, update, review) in [
            ((2, 2, 1), false, Some("v2.3.0"), Some("v3.0.0")),
            ((2, 3, 0), false, None, Some("v3.0.0")),
            ((3, 0, 0), false, None, None),
            ((2, 2, 8), true, Some("v2.2.9"), Some("v2.3.0")),
            ((2, 2, 9), true, None, Some("v2.3.0")),
            ((2, 3, 0), true, None, Some("v3.0.0")),
        ] {
            let plan = pick(current, &releases, nightly)?;
            assert_eq!(plan.update.as_deref(), update);
            assert_eq!(plan.review.as_ref().map(|r| r.details().0), review);
        }
        Ok(())
    }

    #[test]
    fn nightly_needs_a_complete_chain_of_stable_patches_without_warnings() -> Result<()> {
        let current = (4, 0, 1);
        let mut releases = [
            "v4.0.3",
            "v4.0.2",
            "v4.0.4",
            "v4.0.4-rc.1",
            "v4.0.5",
            "v4.1.0",
        ]
        .map(release);
        releases[2]["prerelease"] = json!(true);
        releases[4]["draft"] = json!(true);
        assert_eq!(
            pick(current, &releases, true)?.update.as_deref(),
            Some("v4.0.3")
        );
        let blocked = |releases: &[Value], tag: &str| -> Result<()> {
            let plan = pick(current, releases, true)?;
            assert!(plan.update.is_none());
            assert!(
                matches!(plan.review, Some(Review::Blocked {tag: actual, ..}) if actual == tag)
            );
            Ok(())
        };
        blocked(&releases[..1], "v4.0.3")?;
        for warning in [
            "",
            "Breaking change",
            "Migration guide",
            "Action required",
            "Manual step",
        ] {
            releases[1]["body"] = json!(warning);
            blocked(&releases, "v4.0.2")?;
        }
        assert!(parse("v4.0.+2").is_none());
        Ok(())
    }
}
