//! A separate workstation service can detect a dead relay as well as a dead
//! upstream. Never infer an outage from an individual generation or a quota.
//!
//! Predator's nightly upgrade waits for a moment with no web connections, so
//! an idle workstation must not reach Predator every check. It checks only
//! its local relay, and reaches Predator around recent generations, during a
//! suspected outage, and every half hour.
use super::{LISTEN, Login, central, private_key, selection_lock, switch_locked, util};
use anyhow::{Context, Result, ensure};
use std::{
    fs,
    path::Path,
    time::{Duration, Instant, SystemTime},
};

/// The relay stamps this file in the gateway directory for each generation.
const USED: &str = "relay-used";
/// Recent generations keep full-rate checks of Predator.
const ACTIVE: Duration = Duration::from_secs(10 * 60);
/// An idle workstation still notices an outage within this interval.
const IDLE_PROBE: Duration = Duration::from_secs(30 * 60);

pub(super) fn mark_used(dir: &Path) -> Result<()> {
    fs::File::options()
        .create(true)
        .append(true)
        .open(dir.join(USED))?
        .set_modified(SystemTime::now())?;
    Ok(())
}

/// Time since the relay's last generation. A future stamp counts as current.
fn last_use(dir: &Path) -> Result<Option<Duration>> {
    match fs::metadata(dir.join(USED)) {
        Ok(meta) => Ok(Some(meta.modified()?.elapsed().unwrap_or_default())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn reach_predator(failures: u8, used: Option<Duration>, probed: Option<Duration>) -> bool {
    failures > 0
        || used.is_some_and(|age| age < ACTIVE)
        || probed.is_none_or(|age| age >= IDLE_PROBE)
}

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

fn down<T>(what: &str, result: Result<T, ureq::Error>) -> Result<bool> {
    match result {
        Ok(_) | Err(ureq::Error::StatusCode(429)) => Ok(false),
        Err(
            e @ (ureq::Error::StatusCode(500..=599)
            | ureq::Error::Io(_)
            | ureq::Error::ConnectionFailed
            | ureq::Error::Timeout(_)),
        ) => {
            eprintln!("{what} unavailable: {e}");
            Ok(true)
        }
        Err(e) => Err(e.into()),
    }
}

fn unavailable(dir: &Path, agent: &ureq::Agent) -> Result<bool> {
    let key = private_key(&dir.join("client-key"))?;
    down(
        "Predator catalog via relay",
        agent
            .get(format!("http://{LISTEN}/v1/models"))
            .header("Authorization", format!("Bearer {key}"))
            .call(),
    )
}

/// The relay answers its own health route without reaching Predator.
fn relay_down(agent: &ureq::Agent) -> Result<bool> {
    down(
        "Relay",
        agent.get(format!("http://{LISTEN}/healthz")).call(),
    )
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
    let mut probed: Option<Instant> = None;
    loop {
        if central(dir)? {
            switched = false;
            let selected = fs::metadata(dir.join("gateway.json"))?.modified()?;
            let failed = if reach_predator(
                outage.failures,
                last_use(dir)?,
                probed.map(|at| at.elapsed()),
            ) {
                probed = Some(Instant::now());
                unavailable(dir, agent)?
            } else {
                relay_down(agent)?
            };
            if outage.observe(selected, failed) {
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

#[test]
fn an_idle_workstation_reaches_predator_only_every_half_hour() -> Result<()> {
    let min = |m: u64| Some(Duration::from_secs(m * 60));
    assert!(reach_predator(0, None, None));
    assert!(!reach_predator(0, None, min(1)));
    assert!(!reach_predator(0, min(11), min(29)));
    assert!(reach_predator(0, None, min(30)));
    assert!(reach_predator(0, min(2), min(1)));
    assert!(reach_predator(1, None, min(1)));

    let dir = tempfile::tempdir()?;
    assert_eq!(last_use(dir.path())?, None);
    mark_used(dir.path())?;
    assert!(last_use(dir.path())?.is_some_and(|age| age < ACTIVE));
    Ok(())
}
