mod notices;

use crate::{
    app_release::{HERMES, HermesRelease, IMMICH, Plan},
    predator_boot,
    update_immich::{self, Pins},
    util,
};
use anyhow::{Context, Result, anyhow, ensure};
use chrono::{Local, Timelike};
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead as _, BufReader},
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, SystemTime},
};

const MIN_FREE: u64 = 30 * 1024 * 1024 * 1024;
// Avoid sampling the same instant in the workstations' 30s probe cycles.
const RECHECK: Duration = Duration::from_secs(5 * 60 - 7);
/// CLIProxy appends a row to a daily `pace-events-*.jsonl` here for each
/// upstream request it finishes.
const CLIPROXY_STATE: &str = "/var/lib/cliproxy/.cliproxy-rs";
/// Agents pause between turns; don't restart CLIProxy during a session.
const CLIPROXY_QUIET: Duration = Duration::from_secs(10 * 60);
/// Out-link of the last build that hasn't been activated. It keeps that system
/// through the midnight garbage collection so the next build can reuse it.
const CANDIDATE: &str = "/nix/var/nix/gcroots/predator-upgrade";
const MAINTENANCE: &[&str] = &[
    "db-backup.service",
    "ente-db-backup.service",
    "hermes-backup.service",
    "recovery-backup.service",
    "restic-*.service",
    "sanoid.service",
    "zfs-scrub*.service",
    "zpool-trim.service",
    "fstrim.service",
    "nix-gc.service",
    "podman-retire-images.service",
    // Sent by this upgrade just before it may reboot.
    "healthchecks-ping@nixos-upgrade.service",
];

/// Flake inputs the nightly upgrade keeps at their locked revisions.
const HELD_INPUTS: &[&str] = &[
    // Predator can't build these packages; a workstation deploy refreshes them.
    "nixpkgs-workstation-built",
    // Telegram uses rust-bin.stable.latest from this overlay.
    "rust-overlay",
    // Private and workstation-only; root on Predator has no GitHub key.
    "sleev-offline",
    // Workstation app branches have no stable patch boundary.
    "hex",
    "neovim-nightly-overlay",
    // Overridden with the installed Hermes revision or an eligible patch.
    "hermes-agent",
    "hermes-release-stamp",
    // Always override from the running system, even when GitHub is unavailable.
    "immich-pins",
];

/// The flake's direct inputs minus `HELD_INPUTS`, from `nix flake metadata --json`.
fn refreshed_inputs(metadata: &str) -> Result<Vec<String>> {
    let locks = &serde_json::from_str::<serde_json::Value>(metadata)?["locks"];
    let root = locks["root"].as_str().context("flake lock names no root")?;
    let inputs = locks["nodes"][root]["inputs"]
        .as_object()
        .context("flake lock root has no inputs")?;
    for held in HELD_INPUTS {
        ensure!(
            inputs.contains_key(*held),
            "held input {held} is no longer a flake input"
        );
    }
    Ok(inputs
        .keys()
        .filter(|name| !HELD_INPUTS.contains(&name.as_str()))
        .cloned()
        .collect())
}

fn capture(program: &str, args: &[&str]) -> Result<String> {
    util::output("timeout", &[&["30s", program], args].concat())
}

fn available_bytes(output: &str) -> Result<u64> {
    let mut lines = output.lines();
    ensure!(lines.next().is_some(), "missing df header");
    let bytes = lines.next().context("missing root filesystem in df")?;
    ensure!(lines.next().is_none(), "multiple root filesystems in df");
    bytes.trim().parse().context("invalid free space in df")
}

#[derive(Deserialize)]
struct LoginSession {
    session: String,
    class: String,
}

/// A process left running after logout keeps its session listed as "closing",
/// so only sessions in another state count.
fn has_login(output: &str, state: impl Fn(&str) -> Result<String>) -> Result<bool> {
    for session in serde_json::from_str::<Vec<LoginSession>>(output)? {
        if !matches!(session.class.as_str(), "manager" | "manager-early")
            && state(&session.session)?.trim() != "closing"
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn session_state(id: &str) -> Result<String> {
    capture(
        "loginctl",
        &["show-session", id, "--property=State", "--value"],
    )
}

/// Fails while CLIProxy finished a request within `CLIPROXY_QUIET` of `now`.
/// Catalog probes, Pace calls and Caddy's pooled upstream connections add no
/// rows, so they don't count as use.
fn cliproxy_quiet(dir: &Path, now: SystemTime) -> Result<()> {
    let mut last = None;
    for entry in fs::read_dir(dir).with_context(|| format!("read {}", dir.display()))? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with("pace-events-") && name.ends_with(".jsonl") {
            last = last.max(Some(entry.metadata()?.modified()?));
        }
    }
    if let Some(last) = last {
        // A timestamp in the future counts as current use.
        let age = now.duration_since(last).unwrap_or_default();
        ensure!(age >= CLIPROXY_QUIET, "last request {}s ago", age.as_secs());
    }
    Ok(())
}

/// `ss -HntOi state established` emits a single line per connection. Caddy
/// keeps idle sockets open for minutes. Require empty queues and a quiet
/// interval in both directions. Missing TCP_INFO never certifies idleness.
fn clients_quiet(output: &str) -> Result<()> {
    for line in output.lines().filter(|l| !l.trim().is_empty()) {
        let mut fields = line.split_whitespace();
        let rx = fields.next();
        let tx = fields.next();
        let local = fields.next().context("missing local socket address")?;
        let (_, port) = local.rsplit_once(':').context("missing local port")?;
        ensure!(port != "22", "an SSH client was connected");
        let quiet = || -> Result<()> {
            ensure!(
                matches!(port, "80" | "443" | "4096" | "14096"),
                "unexpected client port: {port}"
            );
            ensure!(
                rx == Some("0") && tx == Some("0"),
                "traffic queued on port {port}"
            );
            for key in ["lastsnd:", "lastrcv:"] {
                let age = fields
                    .clone()
                    .find_map(|field| field.strip_prefix(key))
                    .context("missing web socket activity time")?
                    .parse::<u64>()?;
                ensure!(age >= 10_000, "traffic on port {port} {age}ms ago");
            }
            Ok(())
        };
        quiet().context("a web client was active")?;
    }
    Ok(())
}

/// Fails while the host is in use. The outermost message names the reason for
/// the operator's email, so keep numbers and command output in its causes.
fn check_idle(user: &str) -> Result<()> {
    ensure!(
        !has_login(
            &capture("loginctl", &["list-sessions", "--json=short"])?,
            session_state
        )?,
        "someone was logged in"
    );
    // Direct SSH and public web connections. Remote CLIProxy clients arrive
    // through Caddy on 443, which holds its own idle connections to :8317, so
    // CLIProxy use is judged by its request log instead.
    let connections = capture(
        "ss",
        &[
            "-HntOi",
            "state",
            "established",
            "( sport = :22 or sport = :80 or sport = :443 or sport = :4096 or sport = :14096 )",
        ],
    )?;
    clients_quiet(&connections)?;
    cliproxy_quiet(Path::new(CLIPROXY_STATE), SystemTime::now()).context("CLIProxy was in use")?;
    let load: f64 = util::read("/proc/loadavg")?
        .split_whitespace()
        .next()
        .context("missing one-minute load average")?
        .parse()?;
    if !(0.0..=1.0).contains(&load) {
        return Err(anyhow!("load {load:.2}").context("the processor was busy"));
    }
    let units = capture(
        "systemctl",
        &[
            &[
                "list-units",
                "--type=service",
                "--state=active,activating,deactivating",
                "--no-legend",
                "--no-pager",
                "--plain",
            ],
            MAINTENANCE,
        ]
        .concat(),
    )?;
    ensure!(
        units.trim().is_empty(),
        "a backup or maintenance job was running"
    );
    ensure!(
        capture("zpool", &["status", "-x"])?.trim() == "all pools are healthy",
        "a ZFS pool was not healthy"
    );
    ensure!(
        !capture("zpool", &["status"])?.contains(" in progress"),
        "a ZFS scan or trim was running"
    );
    capture(
        "runuser",
        &[
            "-u",
            user,
            "--",
            "/run/current-system/sw/bin/hermes-maintenance-idle",
        ],
    )
    .context("Hermes was working")?;
    Ok(())
}

/// Local wall-clock hours in which a phase may start.
#[derive(Clone, Copy)]
struct Window {
    phase: &'static str,
    start: u32,
    end: u32,
}

/// A build usually takes under 30 minutes, but large rebuilds have taken over
/// two hours. One that starts late may miss the activation window.
const BUILD: Window = Window {
    phase: "build",
    start: 1,
    end: 6,
};
const ACTIVATION: Window = Window {
    phase: "activation",
    start: 4,
    end: 8,
};
const REBOOT: Window = Window {
    phase: "reboot",
    ..ACTIVATION
};

impl Window {
    /// Whether the window has opened; `None` once it has closed.
    fn open(self, hour: u32) -> Option<bool> {
        (hour < self.end).then_some(hour >= self.start)
    }
}

fn root_free() -> Result<u64> {
    available_bytes(&capture("df", &["-B1", "--output=avail", "/"])?)
}

fn collect_unused() -> Result<()> {
    // Store GC alone: generation retirement belongs to predator-boot.
    util::run("nix", &["store", "gc"]).context("collect unused Nix build inputs")
}

/// What kept the host busy, with the number of checks that found it.
type Blockers = BTreeMap<String, u32>;

enum Slot {
    Idle,
    Missed(Blockers),
}

/// Waits for an idle host until `window` closes.
fn wait_until_idle(user: &str, window: Window) -> Result<Slot> {
    let mut blockers = Blockers::new();
    while let Some(open) = window.open(Local::now().hour()) {
        if open {
            let bytes = root_free()?;
            ensure!(
                bytes >= MIN_FREE,
                "root has {:.1} GiB free; the daily upgrade requires at least 30 GiB",
                bytes as f64 / (1024.0 * 1024.0 * 1024.0)
            );
            match check_idle(user) {
                Ok(()) if window.open(Local::now().hour()).is_some() => return Ok(Slot::Idle),
                Ok(()) => break,
                Err(error) => {
                    eprintln!("Predator {} deferred: {error:#}", window.phase);
                    *blockers.entry(error.to_string()).or_default() += 1;
                }
            }
        }
        thread::sleep(RECHECK);
    }
    eprintln!(
        "No verified idle slot for the {} before {:02}:00; skipping it today",
        window.phase, window.end
    );
    Ok(Slot::Missed(blockers))
}

/// Whether tonight's build can start.
pub fn ready(user: &str) -> Result<bool> {
    match wait_until_idle(user, BUILD)? {
        Slot::Idle => Ok(true),
        Slot::Missed(blockers) => {
            skip(&blockers)?;
            Ok(false)
        }
    }
}

/// Ends a night whose host never went idle. The run itself worked, so it still
/// pings Healthchecks, which only reports nights without a run.
fn skip(blockers: &Blockers) -> Result<()> {
    notices::skipped(blockers)?;
    ping()
}

fn ping() -> Result<()> {
    util::run(
        "systemctl",
        &[
            "start",
            "--no-block",
            "healthchecks-ping@nixos-upgrade.service",
        ],
    )
}

/// Runs Nix with its log in the journal. The error gives the cause, not the
/// exit status, because it ends up in an email.
fn nix(args: &[&str]) -> Result<()> {
    let mut child = Command::new("nix")
        .args(args)
        .stderr(Stdio::piped())
        .spawn()
        .context("start nix")?;
    let mut log = Vec::new();
    for line in BufReader::new(child.stderr.take().context("nix stderr missing")?).split(b'\n') {
        let line = String::from_utf8_lossy(&line?).into_owned();
        eprintln!("{line}");
        log.push(line);
    }
    let status = child.wait()?;
    ensure!(
        status.success(),
        "{}",
        nix_error(&log).unwrap_or_else(|| format!("nix exited {status}"))
    );
    Ok(())
}

/// The first build that failed by itself, with the line of its log that says
/// why, or else Nix's last error.
fn nix_error(log: &[String]) -> Option<String> {
    let broken = log.iter().enumerate().find_map(|(index, line)| {
        let path = line
            .strip_prefix("error: Cannot build '")?
            .strip_suffix(".drv'.")?;
        let reason = log.get(index + 1)?.trim().strip_prefix("Reason: ")?;
        // Skip the hash in /nix/store/<hash>-<name>.
        let (_, name) = path.split_once('-')?;
        (!reason.contains("dependency failed") && !reason.contains("dependencies failed"))
            .then_some((index, name, reason))
    });
    let Some((index, name, reason)) = broken else {
        return log
            .iter()
            .filter_map(|line| line.trim().strip_prefix("error: "))
            .next_back()
            .map(str::to_owned);
    };
    let output: Vec<_> = log[index + 1..]
        .iter()
        .take_while(|line| !line.starts_with("error: "))
        .filter_map(|line| line.trim_start().strip_prefix("> "))
        .collect();
    let detail = output
        .iter()
        .rfind(|line| {
            let line = line.to_lowercase();
            line.contains("error") || line.contains("fail")
        })
        .or(output.last())
        .unwrap_or(&reason);
    Some(format!("{name} did not build: {detail}"))
}

// A release can pass the notes check but fail to fetch or apply local patches.
// Only attribute a failed build to Hermes if the installed revision still builds.
fn build_with_hermes(
    current: &HermesRelease,
    plan: &mut Result<Plan<String>>,
    mut build: impl FnMut(&str, &str) -> Result<()>,
) -> Result<()> {
    let Some(tag) = plan.as_ref().ok().and_then(|p| p.update.as_deref()) else {
        return build(&current.tag, &current.revision);
    };
    if let Err(error) = build(tag, tag) {
        eprintln!(
            "Build with Hermes {tag} failed: {error:#}; retrying with {}",
            current.tag
        );
        build(&current.tag, &current.revision)
            .context("build with installed Hermes also failed")?;
        *plan = Err(error.context(format!("build with Hermes {tag} failed")));
    }
    Ok(())
}

/// A host too busy to activate the build skips the night, and the next run
/// reuses that build. Only real failures fail the unit.
pub fn upgrade(flake: &str, user: &str) -> Result<()> {
    let (source, host) = flake
        .rsplit_once('#')
        .context("expected a deployed flake reference with a hostname")?;
    let running = Path::new("/run/current-system").canonicalize()?;
    let current = HermesRelease::deployed(&running)?;
    let inputs = refreshed_inputs(&util::output(
        "nix",
        &["flake", "metadata", "--json", source],
    )?)?;
    let scratch = tempfile::tempdir_in("/run")?;
    let target = format!("{source}#nixosConfigurations.{host}.config.system.build.toplevel");
    let active = Pins::deployed(&running)?;
    let planned = notices::select(IMMICH, &active.version, update_immich::prepare(&active))
        .unwrap_or_else(|| active.clone());
    let pins = scratch.path().join("immich");
    fs::create_dir(&pins)?;
    planned.write(&pins.join("images.json"))?;
    let immich_input = format!("path:{}", util::path(&pins)?);
    let mut hermes = HERMES.check(&util::agent(20), current.version, true);
    build_with_hermes(&current, &mut hermes, |release, reference| {
        eprintln!(
            "Building Predator with Hermes {release} and refreshed {}",
            inputs.join(", ")
        );
        let hermes_input = format!("github:{}/{reference}", HERMES.repo);
        // Nix exposes the revision but discards the tag. Give each attempt its own stamp.
        let stamp = scratch.path().join(release);
        fs::create_dir(&stamp)?;
        fs::write(
            stamp.join("flake.nix"),
            format!("{{ outputs = {{ self }}: {{ releaseTag = \"{release}\"; }}; }}\n"),
        )?;
        let stamp_input = format!("path:{}", util::path(&stamp)?);
        let mut args = vec!["build", "--refresh", "--no-write-lock-file"];
        for input in &inputs {
            args.extend(["--update-input", input]);
        }
        args.extend([
            "--override-input",
            "hermes-agent",
            &hermes_input,
            "--override-input",
            "hermes-release-stamp",
            &stamp_input,
            "--override-input",
            "immich-pins",
            &immich_input,
            "--out-link",
            CANDIDATE,
            &target,
        ]);
        nix(&args)
    })?;
    let patch = notices::select(HERMES, &current.tag, hermes);
    let release = patch.as_deref().unwrap_or(&current.tag);
    let system = Path::new(CANDIDATE).canonicalize()?;
    ensure!(
        Pins::deployed(&system)? == planned,
        "built Immich pins differ from the planned images"
    );
    let candidate = HermesRelease::deployed(&system)?;
    ensure!(
        candidate.tag == release && (candidate.revision != current.revision) == patch.is_some(),
        "built Hermes release differs from planned {release}"
    );
    // The out-link protects the candidate throughout both activation checks.
    if root_free()? < MIN_FREE {
        eprintln!("Build crossed the root free-space floor; collecting before the idle check");
        collect_unused()?;
    }
    if let Slot::Missed(blockers) = wait_until_idle(user, ACTIVATION)? {
        return skip(&blockers);
    }
    if patch.is_some() {
        eprintln!("Hermes revision changed; backing up and verifying its state before activation");
        util::run("systemctl", &["start", "hermes-backup.service"])?;
        if let Slot::Missed(blockers) = wait_until_idle(user, ACTIVATION)? {
            return skip(&blockers);
        }
    }
    if active != planned {
        eprintln!(
            "Backing up and verifying Immich before activating {}",
            planned.version
        );
        update_immich::backup()?;
        if let Slot::Missed(blockers) = wait_until_idle(user, ACTIVATION)? {
            return skip(&blockers);
        }
        active.verify_live()?;
    }
    match predator_boot::switch(&system)? {
        predator_boot::SwitchOutcome::Activated => {}
        predator_boot::SwitchOutcome::RebootRequired => {
            eprintln!("Predator's new system takes full effect after a reboot");
        }
    }
    if active != planned {
        planned
            .verify_live()
            .context("verify upgraded Immich before reporting success")?;
    }
    // The system profile now holds this build.
    fs::remove_file(CANDIDATE).with_context(|| format!("remove {CANDIDATE}"))?;
    collect_unused()?;
    notices::upgraded()?;
    ping()?;
    reboot_for_new_boot_files(&system, user)
}

/// Reboots an idle host once its new system boots another kernel or initrd. A
/// night that stays busy leaves this to the next one. Comparing with the booted
/// system also covers manual deploys.
fn reboot_for_new_boot_files(system: &Path, user: &str) -> Result<()> {
    if !boots_differently(Path::new("/run/booted-system"), system)? {
        return Ok(());
    }
    eprintln!("The new system has another kernel or initrd; rebooting once Predator is idle");
    if let Slot::Idle = wait_until_idle(user, REBOOT)? {
        util::run("systemctl", &["reboot"])?;
    }
    Ok(())
}

fn boots_differently(booted: &Path, system: &Path) -> Result<bool> {
    for file in ["kernel", "initrd", "kernel-modules"] {
        let target = |root: &Path| {
            let path = root.join(file);
            fs::canonicalize(&path).with_context(|| format!("resolve {}", path.display()))
        };
        if target(booted)? != target(system)? {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_open_sessions_beyond_the_user_manager_are_logins() -> Result<()> {
        let state = |id: &str| {
            Ok(match id {
                "left" => "closing\n",
                _ => "active\n",
            }
            .to_owned())
        };
        let login = |output: &str| has_login(output, state);
        let manager = r#"{"session":"1","class":"manager"}"#;
        let left = r#"{"session":"left","class":"user"}"#;
        let open = r#"{"session":"3","class":"user"}"#;
        assert!(!login(&format!("[{manager}]"))?);
        assert!(!login(&format!("[{manager},{left}]"))?);
        assert!(login(&format!("[{manager},{left},{open}]"))?);
        assert!(login(r#"[{"session":"4","class":"future-class"}]"#)?);
        assert!(login("[{}]").is_err());
        Ok(())
    }

    #[test]
    fn idle_http_keepalives_are_safe_but_ssh_and_active_or_unknown_sockets_block() -> Result<()> {
        let idle =
            "0 0 [::ffff:192.168.1.19]:443 [::1]:12345 cubic lastsnd:10000 lastrcv:40000 lastack:2";
        clients_quiet("")?;
        clients_quiet(&format!("{idle}\n{idle}"))?;
        for busy in [
            idle.replace(":443", ":22"),
            idle.replace("0 0 ", "0 1 "),
            idle.replace("10000", "9999"),
            idle.replace("40000", "5"),
            idle.replace("lastrcv:", "unknown:"),
            "unreadable".to_owned(),
        ] {
            assert!(clients_quiet(&format!("{idle}\n{busy}")).is_err());
        }
        Ok(())
    }

    #[test]
    fn only_a_recent_cliproxy_request_counts_as_use() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let now = SystemTime::now();
        let touch = |name: &str, age: u64| -> Result<()> {
            fs::File::create(dir.path().join(name))?
                .set_modified(now - Duration::from_secs(age))?;
            Ok(())
        };
        cliproxy_quiet(dir.path(), now)?;
        touch("config.yaml", 0)?;
        touch("pace-events-20804.jsonl", 3600)?;
        cliproxy_quiet(dir.path(), now)?;
        touch("pace-events-20805.jsonl", 60)?;
        assert!(cliproxy_quiet(dir.path(), now).is_err());
        assert!(cliproxy_quiet(&dir.path().join("missing"), now).is_err());
        Ok(())
    }

    #[test]
    fn refreshes_every_direct_input_except_held_ones() -> Result<()> {
        let metadata = r#"{"locks":{"root":"root","nodes":{"root":{"inputs":{
            "nixpkgs":"nixpkgs","home-manager":"home-manager_2",
            "nixpkgs-workstation-built":"nixpkgs_3","sleev-offline":"sleev-offline",
            "rust-overlay":"rust-overlay","immich-pins":"immich-pins",
            "hex":"hex","neovim-nightly-overlay":"neovim-nightly-overlay",
            "hermes-agent":"hermes-agent","hermes-release-stamp":["hermes-agent"]}},
            "nixpkgs":{}}}}"#;
        assert_eq!(refreshed_inputs(metadata)?, ["home-manager", "nixpkgs"]);
        let renamed = metadata.replace("\"sleev-offline\":", "\"offline\":");
        assert!(refreshed_inputs(&renamed).is_err());
        Ok(())
    }

    #[test]
    fn nix_errors_name_the_cause_not_the_cascade() {
        let error =
            |log: &str| nix_error(&log.lines().map(str::to_owned).collect::<Vec<_>>()).unwrap();
        let build = "\
error: Cannot build '/nix/store/1k4gdxw9vc0ca15c17836lalji8nsnf9-hermes-agent-1.0.6.drv'.
       Reason: builder failed with exit code 1.
       Last 3 log lines:
       > patching file providers/plugin_reload.py
       > 1 out of 2 hunks FAILED
       > patching file terminal_backends/local_env_policy.py
       For full logs, run:
error: Cannot build '/nix/store/dcgv31c3zdlj062sk2wyx2ckyl59lh1a-hermes-agent-env.drv'.
       Reason: 1 dependency failed.";
        assert_eq!(
            error(build),
            "hermes-agent-1.0.6 did not build: 1 out of 2 hunks FAILED"
        );
        assert_eq!(
            error("error:\n   … while fetching the input\n   error: cannot read file from tarball"),
            "cannot read file from tarball"
        );
    }

    #[test]
    fn build_opens_at_one_and_activation_closes_at_eight() {
        assert_eq!(
            [0, 1, 5].map(|h| BUILD.open(h)),
            [Some(false), Some(true), Some(true)]
        );
        assert_eq!([6, 23].map(|h| BUILD.open(h)), [None, None]);
        assert_eq!(
            [3, 4, 7].map(|h| ACTIVATION.open(h)),
            [Some(false), Some(true), Some(true)]
        );
        assert_eq!(ACTIVATION.open(8), None);
    }

    #[test]
    fn only_new_boot_files_need_a_reboot() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let system = |name: &str, kernel: &str| -> Result<std::path::PathBuf> {
            let root = dir.path().join(name);
            fs::create_dir(&root)?;
            for (file, target) in [
                ("kernel", kernel),
                ("initrd", "initrd-1"),
                ("kernel-modules", "modules-1"),
            ] {
                fs::write(dir.path().join(target), "")?;
                std::os::unix::fs::symlink(dir.path().join(target), root.join(file))?;
            }
            Ok(root)
        };
        let booted = system("booted", "kernel-1")?;
        assert!(!boots_differently(&booted, &system("same", "kernel-1")?)?);
        assert!(boots_differently(&booted, &system("newer", "kernel-2")?)?);
        assert!(boots_differently(&booted, dir.path()).is_err());
        Ok(())
    }

    #[test]
    fn free_space_must_be_one_numeric_root_result() -> Result<()> {
        assert_eq!(available_bytes("       Avail\n 32212254720\n")?, MIN_FREE);
        assert!(available_bytes("Avail\n").is_err());
        assert!(available_bytes("Avail\nerror\n").is_err());
        assert!(available_bytes("Avail\n1\n2\n").is_err());
        Ok(())
    }
}
