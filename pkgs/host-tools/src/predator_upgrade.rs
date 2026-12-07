use crate::{predator_boot, t3_cleanup, t3_settings, util};
use anyhow::{Context, Result, bail, ensure};
use chrono::{Local, Timelike, Utc};
use serde::Deserialize;
use std::{env, path::PathBuf, thread, time::Duration};

const MIN_FREE: u64 = 30 * 1024 * 1024 * 1024;
const RECHECK: Duration = Duration::from_secs(5 * 60);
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
];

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
    class: String,
}

fn has_login(output: &str) -> Result<bool> {
    Ok(serde_json::from_str::<Vec<LoginSession>>(output)?
        .iter()
        .any(|session| !matches!(session.class.as_str(), "manager" | "manager-early")))
}

pub fn check_t3() -> Result<()> {
    let home = PathBuf::from(env::var_os("HOME").context("HOME is not set")?);
    let base = t3_settings::resolve_base_dir(&home, None);
    let Some(session) = t3_settings::Session::open_for_cleanup(&base)? else {
        return Ok(());
    };
    let shell = session.shell(Duration::from_secs(15))?;
    ensure!(shell["schemaVersion"] == 2, "unknown T3 shell schema");
    let now = Utc::now();
    for key in ["threads", "archivedThreads"] {
        for item in shell[key]
            .as_array()
            .with_context(|| format!("missing T3 {key}"))?
        {
            ensure!(!t3_cleanup::busy(item, now)?, "T3 has active work");
        }
    }
    Ok(())
}

fn check_idle(user: &str, executable: &str) -> Result<()> {
    ensure!(
        !has_login(&capture("loginctl", &["list-sessions", "--json=short"])?)?,
        "a user is logged in"
    );
    // Include direct SSH and public web/proxy connections. Check T3's job
    // state separately: linked clients may keep a transport open while idle.
    let connections = capture(
        "ss",
        &[
            "-Hnt",
            "state",
            "established",
            "( sport = :22 or sport = :80 or sport = :443 or sport = :4096 or sport = :14096 )",
        ],
    )?;
    ensure!(
        connections.trim().is_empty(),
        "SSH or web clients are connected"
    );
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
        &["-u", user, "--", executable, "t3-maintenance-idle"],
    )?;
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

pub fn wait_until_idle(user: &str) -> Result<()> {
    let executable = env::current_exe().context("locate host-tools")?;
    let executable = util::path(&executable)?;
    for attempt in 0..24 {
        ensure!(
            (4..6).contains(&Local::now().hour()),
            "outside the 04:00 to 06:00 upgrade window"
        );
        let bytes = available_bytes(&capture("df", &["-B1", "--output=avail", "/"])?)?;
        ensure!(
            bytes >= MIN_FREE,
            "root has {:.1} GiB free; the daily upgrade requires at least 30 GiB",
            bytes as f64 / (1024.0 * 1024.0 * 1024.0)
        );
        match check_idle(user, executable) {
            Ok(()) if (4..6).contains(&Local::now().hour()) => return Ok(()),
            Ok(()) => break,
            Err(error) => eprintln!("Predator upgrade deferred: {error:#}"),
        }
        if attempt < 23 {
            thread::sleep(RECHECK);
        }
    }
    bail!("no verified idle slot before 06:00")
}

#[derive(Deserialize)]
struct HermesRelease {
    tag_name: String,
    draft: bool,
    prerelease: bool,
}

fn latest_hermes_release() -> Result<String> {
    let mut response = util::agent(20)
        .get("https://api.github.com/repos/NousResearch/hermes-agent/releases/latest")
        .header("Accept", "application/vnd.github+json")
        .header("User-Agent", "predator-nixos-upgrade")
        .call()
        .context("fetch the latest stable Hermes release")?;
    ensure!(
        response.status().is_success(),
        "GitHub release lookup returned HTTP {}",
        response.status()
    );
    let release: HermesRelease = response.body_mut().read_json()?;
    let version = release
        .tag_name
        .strip_prefix('v')
        .context("Hermes release tag has no v prefix")?;
    let components: Vec<_> = version.split('.').collect();
    ensure!(
        !release.draft
            && !release.prerelease
            && components.len() == 3
            && components.iter().all(|part| part.parse::<u32>().is_ok()
                && part.bytes().all(|byte| byte.is_ascii_digit())),
        "GitHub did not return a stable Hermes release: {}",
        release.tag_name
    );
    Ok(release.tag_name)
}

pub fn upgrade(flake: &str, user: &str) -> Result<()> {
    let (source, host) = flake
        .rsplit_once('#')
        .context("expected a deployed flake reference with a hostname")?;
    let release = latest_hermes_release()?;
    eprintln!("Building Predator with Hermes {release} and refreshed nixpkgs");
    let scratch = tempfile::tempdir_in("/run")?;
    let result = scratch.path().join("system");
    let target = format!("{source}#nixosConfigurations.{host}.config.system.build.toplevel");
    let hermes_input = format!("github:NousResearch/hermes-agent/{release}");
    // Nix exposes the input revision but discards the tag used to select it.
    let stamp = scratch.path().join("hermes-release");
    std::fs::create_dir(&stamp)?;
    std::fs::write(
        stamp.join("flake.nix"),
        format!("{{ outputs = {{ self }}: {{ releaseTag = \"{release}\"; }}; }}\n"),
    )?;
    let stamp_input = format!("path:{}", util::path(&stamp)?);
    util::run(
        "nix",
        &[
            "build",
            "--refresh",
            "--update-input",
            "nixpkgs",
            "--no-write-lock-file",
            "--override-input",
            "hermes-agent",
            &hermes_input,
            "--override-input",
            "hermes-release-stamp",
            &stamp_input,
            "--out-link",
            util::path(&result)?,
            &target,
        ],
    )?;
    let system = result.canonicalize()?;
    let candidate = util::read(system.join("etc/hermes-release-revision"))?;
    let current = util::read("/etc/hermes-release-revision")?;
    wait_until_idle(user).context("defer activation after the build")?;
    if candidate != current {
        eprintln!("Hermes revision changed; backing up and verifying its state before activation");
        util::run("systemctl", &["start", "hermes-backup.service"])?;
        wait_until_idle(user).context("defer activation after the Hermes backup")?;
    }
    match predator_boot::switch(&system)? {
        predator_boot::SwitchOutcome::Activated => Ok(()),
        predator_boot::SwitchOutcome::RebootRequired => {
            eprintln!("Predator's new system is installed and will take effect after reboot");
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_user_manager_is_not_a_login() -> Result<()> {
        assert!(!has_login(r#"[{"class":"manager"}]"#)?);
        assert!(has_login(r#"[{"class":"manager"},{"class":"user"}]"#)?);
        assert!(has_login(r#"[{"class":"future-class"}]"#)?);
        assert!(has_login(r#"[{}]"#).is_err());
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
