//! Held applications don't fail the NixOS upgrade. Report the first release
//! needing review, and persistent failures of the check itself, separately.
use crate::{
    app_release::{App, Plan, parse},
    monitoring, util,
};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, env, path::Path};

#[derive(Default, Deserialize, Serialize)]
struct History {
    announced: BTreeSet<String>,
    failure: Option<Failure>,
}

#[derive(Deserialize, Serialize)]
struct Failure {
    installed: String,
    notified: bool,
}

fn record<T>(
    path: &Path,
    App { name: app, repo }: App,
    installed: &str,
    result: &Result<Plan<T>>,
    send: impl FnOnce(&str, &str) -> Result<()>,
) -> Result<()> {
    let mut history: History = util::load_json(path)?;
    match result {
        Ok(plan) => {
            let recovered = history.failure.take().is_some();
            // A blocked patch can temporarily hide an already announced minor.
            let previous = history.announced.len();
            let version = parse(installed);
            history.announced.retain(|tag| parse(tag) > version);
            if recovered || previous != history.announced.len() {
                // This successful check ends the failure streak even if mail is down.
                util::store_json(path, &history)?;
            }
            let Some(review) = &plan.review else {
                return Ok(());
            };
            let (tag, reason) = review.details();
            if history.announced.contains(tag) {
                return Ok(());
            }
            send(
                &format!("Predator: review {app} {tag}"),
                &format!(
                    "Predator has {app} {installed}. The nightly upgrade will skip {tag}.\n\
                     {reason}\n\nReview the release before changing the workstation pin:\n\
                     https://github.com/{repo}/releases/tag/{tag}"
                ),
            )?;
            history.announced.insert(tag.to_owned());
        }
        Err(error) => {
            // A failed lookup says nothing about a pending manual review.
            match &mut history.failure {
                Some(failure) if failure.installed == installed => {
                    if failure.notified {
                        return Ok(());
                    }
                    send(
                        &format!("Predator: {app} update checks keep failing"),
                        &format!(
                            "Two consecutive attempts to check or prepare an update for {app} {installed} failed.\n\
                             Latest error: {error:#}\n\nSee journalctl -u nixos-upgrade.service on Predator."
                        ),
                    )?;
                    failure.notified = true;
                }
                _ => {
                    history.failure = Some(Failure {
                        installed: installed.to_owned(),
                        notified: false,
                    })
                }
            }
        }
    }
    // Only mark a notice as sent after the recipient was accepted.
    util::store_json(path, &history)
}

pub(super) fn select<T>(app: App, installed: &str, result: Result<Plan<T>>) -> Option<T> {
    let name = app.name;
    match &result {
        Ok(plan) => {
            if let Some(review) = &plan.review {
                let (tag, reason) = review.details();
                eprintln!("{name}: review {tag}: {reason}");
            }
        }
        Err(error) => eprintln!("{name}: holding {installed} for this run: {error:#}"),
    }
    let report = || -> Result<()> {
        let directory =
            env::var_os("STATE_DIRECTORY").context("missing upgrade state directory")?;
        let path = Path::new(&directory).join(format!("{name}.json"));
        record(&path, app, installed, &result, |subject, body| {
            monitoring::mail(
                Path::new(&env::var("UPGRADE_MAIL_KEY_FILE")?),
                &env::var("UPGRADE_MAIL_RECIPIENT")?,
                subject,
                body,
            )
        })
    };
    if let Err(error) = report() {
        eprintln!(
            "{name}: could not record or deliver upgrade notice; continuing NixOS update: {error:#}"
        );
    }
    result.ok()?.update
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_release::{HERMES, IMMICH, Review};
    use anyhow::bail;
    use std::cell::RefCell;

    #[test]
    fn failed_hermes_builds_only_alert_when_the_installed_revision_builds() -> Result<()> {
        use super::super::{HermesRelease, build_with_hermes};
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("Hermes.json");
        let installed = HermesRelease {
            tag: "v1.1.2".into(),
            version: (1, 1, 2),
            revision: "a".repeat(40),
        };
        let mut sent = 0;
        for (retry_ok, expected) in [(true, 0), (false, 0), (true, 1), (true, 1)] {
            let mut plan = Ok(Plan {
                update: Some("v1.1.3".into()),
                review: None,
            });
            let mut attempts = [
                ("v1.1.3", "v1.1.3"),
                ("v1.1.2", installed.revision.as_str()),
            ]
            .into_iter();
            let result = build_with_hermes(&installed, &mut plan, |tag, reference| {
                assert_eq!(attempts.next(), Some((tag, reference)));
                if tag == "v1.1.3" || !retry_ok {
                    bail!("build failed");
                }
                Ok(())
            });
            assert_eq!(attempts.next(), None);
            assert_eq!(result.is_ok(), retry_ok);
            if retry_ok {
                assert!(plan.is_err());
                record(&path, HERMES, &installed.tag, &plan, |_, body| {
                    assert!(body.contains("v1.1.3"));
                    sent += 1;
                    Ok(())
                })?;
            }
            assert_eq!(sent, expected);
        }
        Ok(())
    }

    #[test]
    fn pending_review_survives_a_patch_and_an_outage_without_repeating() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("Hermes.json");
        let sent = RefCell::new(Vec::new());
        let submit = |installed: &str, result: Result<Plan<String>>| {
            record(&path, HERMES, installed, &result, |subject, _| {
                sent.borrow_mut().push(subject.to_owned());
                Ok(())
            })
        };
        let pending = || {
            Ok(Plan {
                update: Some("v1.1.3".into()),
                review: Some(Review::NewSeries("v1.2.0".into())),
            })
        };
        submit("v1.1.2", pending())?;
        submit("v1.1.3", Err(anyhow::anyhow!("timeout")))?;
        submit("v1.1.3", pending())?;
        submit("v1.1.3", Ok(Plan::blocked("v1.1.4", "migration")))?;
        submit("v1.1.4", pending())?;
        assert_eq!(
            *sent.borrow(),
            [
                "Predator: review Hermes v1.2.0",
                "Predator: review Hermes v1.1.4"
            ]
        );
        Ok(())
    }

    #[test]
    fn failures_need_two_attempts_and_rearm_after_recovery() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("Immich.json");
        let sent = std::cell::Cell::new(0);
        let submit = |result: Result<Plan<()>>| {
            record(&path, IMMICH, "v4.0.1", &result, |_, _| {
                sent.set(sent.get() + 1);
                Ok(())
            })
        };
        let fail = || submit(Err(anyhow::anyhow!("image unavailable")));
        let recover = || {
            submit(Ok(Plan {
                update: None,
                review: None,
            }))
        };
        fail()?;
        recover()?;
        fail()?;
        assert_eq!(sent.get(), 0);
        fail()?;
        fail()?;
        assert_eq!(sent.get(), 1);
        recover()?;
        fail()?;
        fail()?;
        assert_eq!(sent.get(), 2);
        Ok(())
    }

    #[test]
    fn retry_unaccepted_mail_until_delivery() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("Immich.json");
        let blocked = Ok(Plan::<()>::blocked("v4.0.2", "sidecar changed"));
        let failed = Err::<Plan<()>, _>(anyhow::anyhow!("timeout"));
        let transient = || {
            record(&path, IMMICH, "v4.0.1", &failed, |_, _| {
                panic!("first failure")
            })
        };
        transient()?;
        assert!(record(&path, IMMICH, "v4.0.1", &blocked, |_, _| bail!("offline")).is_err());
        transient()?;
        let sent = std::cell::Cell::new(0);
        for _ in 0..2 {
            record(&path, IMMICH, "v4.0.1", &blocked, |_, body| {
                assert!(body.contains("sidecar changed"));
                assert!(body.contains("https://github.com/immich-app/immich/releases/tag/v4.0.2"));
                sent.set(sent.get() + 1);
                Ok(())
            })?;
        }
        assert_eq!(sent.get(), 1);
        Ok(())
    }
}
