//! A separate workstation service can detect a dead relay as well as a dead
//! upstream. Never infer an outage from an individual generation or a quota.
use super::{LISTEN, Login, central, private_key, selection_lock, switch_locked, util};
use anyhow::{Context, Result, ensure};
use std::{
    fs,
    path::Path,
    time::{Duration, SystemTime},
};

#[derive(Default)]
struct Outage {
    selection: Option<SystemTime>,
    failures: u8,
    notified: bool,
}

impl Outage {
    fn observe(&mut self, selection: SystemTime, unavailable: bool) -> bool {
        if !unavailable || self.selection != Some(selection) {
            *self = Self::default();
        }
        if unavailable {
            self.selection = Some(selection);
            self.failures = self.failures.saturating_add(1);
        }
        self.failures >= 3
    }
}

fn unavailable(dir: &Path, agent: &ureq::Agent) -> Result<bool> {
    let key = private_key(&dir.join("client-key"))?;
    match agent
        .get(format!("http://{LISTEN}/v1/models"))
        .header("Authorization", format!("Bearer {key}"))
        .call()
    {
        Ok(_) | Err(ureq::Error::StatusCode(429)) => Ok(false),
        Err(
            e @ (ureq::Error::StatusCode(500..=599)
            | ureq::Error::Io(_)
            | ureq::Error::ConnectionFailed
            | ureq::Error::Timeout(_)),
        ) => {
            eprintln!("Predator catalog via relay unavailable: {e}");
            Ok(true)
        }
        Err(e) => Err(e.into()),
    }
}

fn fallback(dir: &Path, agent: &ureq::Agent, selection: SystemTime) -> Result<bool> {
    // Both routes need Sleev. An offline laptop must not silently change modes.
    std::net::TcpStream::connect(("127.0.0.1", 17321)).context("Sleev unavailable")?;
    for (provider, login, url) in [
        (
            "Claude",
            Login::Claude,
            "https://api.anthropic.com/v1/models",
        ),
        ("Codex", Login::Codex, super::pace::CODEX_USAGE),
    ] {
        ensure!(login.status()?.is_some(), "{provider} is signed out");
        // A challenge on the real TLS endpoint proves reachability without
        // exporting either native client's OAuth credentials.
        ensure!(
            matches!(agent.get(url).call(), Err(ureq::Error::StatusCode(401))),
            "{provider} did not return its authentication challenge"
        );
    }
    let _lock = selection_lock(dir)?;
    if !central(dir)?
        || fs::metadata(dir.join("gateway.json"))?.modified()? != selection
        || !unavailable(dir, agent)?
    {
        return Ok(false);
    }
    switch_locked(dir, false)?;
    Ok(true)
}

fn notify(title: &str, body: &str) -> Result<()> {
    eprintln!("{title}: {body}");
    util::run(
        "/usr/bin/timeout",
        &[
            "5",
            "/usr/bin/notify-send",
            "--app-name=Sleev",
            "--urgency=critical",
            "--expire-time=0",
            title,
            body,
        ],
    )
}

pub(super) fn watch(dir: &Path, agent: &ureq::Agent) -> Result<()> {
    let mut outage = Outage::default();
    let mut switched = false;
    loop {
        if central(dir)? {
            switched = false;
            let selected = fs::metadata(dir.join("gateway.json"))?.modified()?;
            if outage.observe(selected, unavailable(dir, agent)?) {
                match fallback(dir, agent, selected) {
                    Ok(true) => switched = true,
                    Ok(false) => outage = Outage::default(),
                    Err(error) => {
                        eprintln!("Cannot switch to local: {error:#}");
                        if !outage.notified {
                            notify(
                                "Predator unreachable — local switch blocked",
                                "Check your network, native logins and client settings. Run host-tools cliproxy status.",
                            )?;
                            outage.notified = true;
                        }
                    }
                }
            }
        } else {
            outage = Outage::default();
        }
        // The desktop notification bus may start later than the user manager.
        // Retry delivery in local mode without repeating the switch.
        if switched {
            match notify(
                "Predator unreachable — switched to local logins",
                "Reopen Claude Code, Codex and OpenCode. Return with host-tools cliproxy predator.",
            ) {
                Ok(()) => switched = false,
                Err(e) => eprintln!("Retrying desktop notification next check: {e:#}"),
            }
        }
        std::thread::sleep(Duration::from_secs(15));
    }
}

#[test]
fn recovery_or_reselection_cancels_the_outage() {
    let mut outage = Outage::default();
    let first = SystemTime::UNIX_EPOCH;
    let second = first + Duration::from_secs(1);
    for (stamp, failure) in [
        (first, true),
        (first, true),
        (first, false),
        (first, true),
        (first, true),
        (second, true),
        (second, true),
    ] {
        assert!(!outage.observe(stamp, failure));
    }
    assert!(outage.observe(second, true));
}
