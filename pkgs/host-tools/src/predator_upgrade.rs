use crate::{
    app_release, predator_boot,
    update_immich::{self, Pins},
    util,
};
use anyhow::{Context, Result, ensure};
use chrono::{Local, Timelike};
use serde::Deserialize;
use std::{
    fs,
    path::Path,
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
        ensure!(
            age >= CLIPROXY_QUIET,
            "CLIProxy served a request {}s ago",
            age.as_secs()
        );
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
        ensure!(port != "22", "SSH client connected");
        ensure!(
            matches!(port, "80" | "443" | "4096" | "14096"),
            "unexpected client port: {port}"
        );
        ensure!(
            rx == Some("0") && tx == Some("0"),
            "web traffic queued on port {port}"
        );
        for key in ["lastsnd:", "lastrcv:"] {
            let age = fields
                .clone()
                .find_map(|field| field.strip_prefix(key))
                .context("missing web socket activity time")?
                .parse::<u64>()?;
            ensure!(age >= 10_000, "web traffic on port {port} {age}ms ago");
        }
    }
    Ok(())
}

fn check_idle(user: &str) -> Result<()> {
    ensure!(
        !has_login(
            &capture("loginctl", &["list-sessions", "--json=short"])?,
            session_state
        )?,
        "a user is logged in"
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
    cliproxy_quiet(Path::new(CLIPROXY_STATE), SystemTime::now())?;
    let load: f64 = util::read("/proc/loadavg")?
        .split_whitespace()
        .next()
        .context("missing one-minute load average")?
        .parse()?;
    ensure!((0.0..=1.0).contains(&load), "host load is {load:.2}");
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
        "backup or maintenance services are active"
    );
    ensure!(
        capture("zpool", &["status", "-x"])?.trim() == "all pools are healthy",
        "ZFS pools are not healthy"
    );
    ensure!(
        !capture("zpool", &["status"])?.contains(" in progress"),
        "a ZFS scan or trim is running"
    );
    capture(
        "runuser",
        &[
            "-u",
            user,
            "--",
            "/run/current-system/sw/bin/hermes-maintenance-idle",
        ],
    )?;
    Ok(())
}

/// Local wall-clock hours in which a phase may start.
#[derive(Clone, Copy)]
pub struct Window {
    phase: &'static str,
    start: u32,
    end: u32,
}

/// A build usually takes under 30 minutes, but large rebuilds have taken over
/// two hours. One that starts late may miss the activation window and fail.
pub const BUILD: Window = Window {
    phase: "build",
    start: 1,
    end: 6,
};
const ACTIVATION: Window = Window {
    phase: "activation",
    start: 4,
    end: 8,
};

impl Window {
    /// Whether the window has opened; an error once it has closed.
    fn open(self, hour: u32) -> Result<bool> {
        ensure!(
            hour < self.end,
            "no verified idle slot for the {} before {:02}:00",
            self.phase,
            self.end
        );
        Ok(hour >= self.start)
    }
}

fn root_free() -> Result<u64> {
    available_bytes(&capture("df", &["-B1", "--output=avail", "/"])?)
}

fn collect_unused() -> Result<()> {
    // Store GC alone: generation retirement belongs to predator-boot.
    util::run("nix", &["store", "gc"]).context("collect unused Nix build inputs")
}

pub fn wait_until_idle(user: &str, window: Window) -> Result<()> {
    loop {
        if window.open(Local::now().hour())? {
            let bytes = root_free()?;
            ensure!(
                bytes >= MIN_FREE,
                "root has {:.1} GiB free; the daily upgrade requires at least 30 GiB",
                bytes as f64 / (1024.0 * 1024.0 * 1024.0)
            );
            match check_idle(user) {
                Ok(()) => {
                    window.open(Local::now().hour())?;
                    return Ok(());
                }
                Err(error) => eprintln!("Predator {} deferred: {error:#}", window.phase),
            }
        }
        thread::sleep(RECHECK);
    }
}

fn hermes_patch(current: app_release::Version) -> Result<Option<String>> {
    let mut response = util::agent(20)
        .get("https://api.github.com/repos/NousResearch/hermes-agent/releases?per_page=100")
        .header("Accept", "application/vnd.github+json")
        .header("User-Agent", "predator-nixos-upgrade")
        .call()
        .context("fetch Hermes releases")?;
    ensure!(
        response.status().is_success(),
        "GitHub release lookup returned HTTP {}",
        response.status()
    );
    let releases: Vec<serde_json::Value> = response.body_mut().read_json()?;
    Ok(app_release::pick(current, &releases, true)?.map(str::to_owned))
}

pub fn upgrade(flake: &str, user: &str) -> Result<()> {
    let (source, host) = flake
        .rsplit_once('#')
        .context("expected a deployed flake reference with a hostname")?;
    let current = util::read("/etc/hermes-release-revision")?;
    let installed = util::read("/etc/hermes-release-tag")?;
    let installed = installed.trim();
    let version = app_release::parse(installed).context("invalid installed Hermes tag")?;
    let patch = match hermes_patch(version) {
        Ok(tag) => tag,
        Err(error) => {
            eprintln!("hermes: holding {installed} for this run: {error:#}");
            None
        }
    };
    let release = patch.as_deref().unwrap_or(installed);
    let inputs = refreshed_inputs(&util::output(
        "nix",
        &["flake", "metadata", "--json", source],
    )?)?;
    eprintln!(
        "Building Predator with Hermes {release} and refreshed {}",
        inputs.join(", ")
    );
    let scratch = tempfile::tempdir_in("/run")?;
    let target = format!("{source}#nixosConfigurations.{host}.config.system.build.toplevel");
    // A held version must not follow a moved tag or revert to the older lockfile.
    let reference = patch.as_deref().unwrap_or(current.trim());
    let hermes_input = format!("github:NousResearch/hermes-agent/{reference}");
    // Nix exposes the input revision but discards the tag used to select it.
    let stamp = scratch.path().join("hermes-release");
    std::fs::create_dir(&stamp)?;
    std::fs::write(
        stamp.join("flake.nix"),
        format!("{{ outputs = {{ self }}: {{ releaseTag = \"{release}\"; }}; }}\n"),
    )?;
    let stamp_input = format!("path:{}", util::path(&stamp)?);
    let active = Pins::deployed(Path::new("/run/current-system"))?;
    let planned = match update_immich::prepare(&active) {
        Ok(Some(next)) => next,
        Ok(None) => active.clone(),
        Err(error) => {
            // A missing image or an update requiring review must not block NixOS.
            eprintln!("immich: holding {} for this run: {error:#}", active.version);
            active.clone()
        }
    };
    let pins = scratch.path().join("immich");
    fs::create_dir(&pins)?;
    planned.write(&pins.join("images.json"))?;
    let immich_input = format!("path:{}", util::path(&pins)?);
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
    util::run("nix", &args)?;
    let system = Path::new(CANDIDATE).canonicalize()?;
    ensure!(
        Pins::deployed(&system)? == planned,
        "built Immich pins differ from the planned images"
    );
    let candidate = util::read(system.join("etc/hermes-release-revision"))?;
    ensure!(
        util::read(system.join("etc/hermes-release-tag"))?.trim() == release
            && (candidate != current) == patch.is_some(),
        "built Hermes release differs from planned {release}"
    );
    // The out-link protects the candidate throughout both activation checks.
    if root_free()? < MIN_FREE {
        eprintln!("Build crossed the root free-space floor; collecting before the idle check");
        collect_unused()?;
    }
    wait_until_idle(user, ACTIVATION).context("defer activation after the build")?;
    if candidate != current {
        eprintln!("Hermes revision changed; backing up and verifying its state before activation");
        util::run("systemctl", &["start", "hermes-backup.service"])?;
        wait_until_idle(user, ACTIVATION).context("defer activation after the Hermes backup")?;
    }
    if active != planned {
        eprintln!(
            "Backing up and verifying Immich before activating {}",
            planned.version
        );
        update_immich::backup()?;
        wait_until_idle(user, ACTIVATION).context("defer activation after the database backup")?;
        active.verify_live()?;
    }
    match predator_boot::switch(&system)? {
        predator_boot::SwitchOutcome::Activated => {}
        predator_boot::SwitchOutcome::RebootRequired => {
            eprintln!("Predator's new system is installed and will take effect after reboot");
        }
    }
    if active != planned {
        planned
            .verify_live()
            .context("verify upgraded Immich before reporting success")?;
    }
    // The system profile now holds this build.
    fs::remove_file(CANDIDATE).with_context(|| format!("remove {CANDIDATE}"))?;
    collect_unused()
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
    fn build_opens_at_one_and_activation_closes_at_eight() -> Result<()> {
        assert!(!BUILD.open(0)?);
        assert!(BUILD.open(1)? && BUILD.open(5)?);
        assert!(BUILD.open(6).is_err() && BUILD.open(23).is_err());
        assert!(!ACTIVATION.open(3)?);
        assert!(ACTIVATION.open(4)? && ACTIVATION.open(7)?);
        assert!(ACTIVATION.open(8).is_err());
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
