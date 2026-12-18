//! A separate workstation service can detect a dead relay as well as a dead
//! upstream. Never infer an outage from an individual generation or a quota.
//!
//! Predator's nightly upgrade waits for a moment with no web connections, so
//! an idle workstation must not reach Predator every check. It checks only
//! its local relay, and reaches Predator around recent generations, during a
//! suspected outage, and every half hour.
use super::{LISTEN, Login, REMOTE, central, private_key, selection_lock, switch_locked, util};
use anyhow::{Context, Result, ensure};
use std::{
    fs,
    path::Path,
    time::{Duration, Instant, SystemTime},
};

// Five confirmations span four intervals, giving Predator's minute health
// timer a chance to restart CLIProxy before either workstation changes route.
const CHECK_INTERVAL: Duration = Duration::from_secs(30);
const CONFIRMATIONS: u8 = 5;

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
        self.failures >= CONFIRMATIONS
    }
}

/// A failed check counts only while Predator's HTTPS front door answers.
fn down<T>(
    agent: &ureq::Agent,
    what: &str,
    result: Result<T, ureq::Error>,
    front_door: &str,
) -> Result<bool> {
    match result {
        Ok(_) | Err(ureq::Error::StatusCode(429)) => Ok(false),
        Err(
            e @ (ureq::Error::StatusCode(500..=599)
            | ureq::Error::Io(_)
            | ureq::Error::ConnectionFailed
            | ureq::Error::Timeout(_)),
        ) => {
            eprintln!("{what} unavailable: {e}");
            // The local relay can produce its own 502 on network loss.
            // Caddy answers /inference/ itself with 404, even if CLIProxy
            // is hung. Check directly, without sending the workstation key.
            match agent.get(front_door).call() {
                Err(ureq::Error::StatusCode(404)) => Ok(true),
                _ => {
                    eprintln!(
                        "Cannot confirm Predator HTTPS reachability; keeping the selected route"
                    );
                    Ok(false)
                }
            }
        }
        Err(e) => Err(e.into()),
    }
}

fn service_down(dir: &Path, agent: &ureq::Agent) -> Result<bool> {
    let key = private_key(&dir.join("client-key"))?;
    probe(
        agent,
        &format!("http://{LISTEN}/v1/models"),
        &key,
        &format!("{REMOTE}/"),
    )
}

fn probe(agent: &ureq::Agent, models: &str, key: &str, front_door: &str) -> Result<bool> {
    let reply = agent
        .get(models)
        .header("Authorization", format!("Bearer {key}"))
        .call();
    down(agent, "Predator catalog via relay", reply, front_door)
}

/// The relay answers its own health route without reaching Predator.
fn relay_down(agent: &ureq::Agent) -> Result<bool> {
    let reply = agent.get(format!("http://{LISTEN}/healthz")).call();
    down(agent, "Relay", reply, &format!("{REMOTE}/"))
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
        || !service_down(dir, agent)?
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
                service_down(dir, agent)?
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
                                "Predator inference unavailable — local switch blocked",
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
                "Predator inference unavailable — switched to local logins",
                "Reopen Claude Code, Codex and OpenCode. Return with host-tools cliproxy predator.",
            ) {
                Ok(()) => switched = false,
                Err(e) => eprintln!("Retrying desktop notification next check: {e:#}"),
            }
        }
        std::thread::sleep(CHECK_INTERVAL);
    }
}

#[test]
fn recovery_or_reselection_cancels_the_outage() {
    let mut outage = Outage::default();
    let first = SystemTime::UNIX_EPOCH;
    let second = first + Duration::from_secs(1);
    for _ in 0..4 {
        assert!(!outage.observe(first, true));
    }
    assert!(!outage.observe(first, false));
    for stamp in [first, second] {
        for _ in 0..4 {
            assert!(!outage.observe(stamp, true));
        }
    }
    assert!(outage.observe(second, true));
}

#[tokio::test]
async fn relay_failure_requires_independent_predator_response() -> Result<()> {
    use axum::{
        Router,
        http::{HeaderMap, StatusCode},
        routing::get,
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let router = Router::new()
        .route("/models", get(|| async { StatusCode::BAD_GATEWAY }))
        .route("/limited", get(|| async { StatusCode::TOO_MANY_REQUESTS }))
        .route(
            "/inference/",
            get(|headers: HeaderMap| async move {
                assert!(!headers.contains_key("authorization"));
                StatusCode::NOT_FOUND
            }),
        );
    let server = tokio::spawn(async move { axum::serve(listener, router).await });
    tokio::task::spawn_blocking(move || -> Result<()> {
        let agent = super::local_agent();
        let models = format!("{endpoint}/models");
        let front = format!("{endpoint}/inference/");
        assert!(probe(&agent, &models, "local", &front)?);
        assert!(!probe(
            &agent,
            &format!("{endpoint}/limited"),
            "local",
            &front
        )?);
        assert!(!probe(&agent, &models, "local", &models)?);
        let offline = std::net::TcpListener::bind("127.0.0.1:0")?;
        let url = format!("http://{}", offline.local_addr()?);
        drop(offline);
        assert!(!probe(&agent, &models, "local", &url)?);
        assert!(!probe(&agent, &url, "local", &url)?);
        assert!(probe(&agent, &url, "local", &front)?);
        Ok(())
    })
    .await??;
    server.abort();
    Ok(())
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
