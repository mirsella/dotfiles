//! Install root-owned maintenance on the Arch Btrfs workstations.
use crate::util::{output, run};
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::{
    fs,
    io::Write,
    os::unix::fs::{MetadataExt, PermissionsExt, chown, symlink},
    path::{Path, PathBuf},
};

const SYSTEMD: &str = "/etc/systemd/system";
/// A Nix profile keeps the root units' host-tools alive across garbage collection.
const PROFILE: &str = "/nix/var/nix/profiles/host-tools";
const LIBEXEC: &str = "/usr/local/libexec/host-tools";
const NIX_SETTINGS: [(&str, &str); 5] = [
    ("min-free", "10737418240"),
    ("max-free", "21474836480"),
    ("auto-optimise-store", "true"),
    // Keep optional cache outages from aborting builds; Nix logs the failure.
    ("fallback", "true"),
    // Arch's Nix links the system libcurl. Since libcurl 8.24.0, an HTTP/2
    // transfer that Nix pauses when its download buffer fills never resumes,
    // so large substitutions hang without an error. Drop this once
    // https://github.com/curl/curl/issues/24411 is fixed in Arch's curl.
    ("http2", "false"),
];
const TIMESHIFT_SCHEDULE: [(&str, &str); 10] = [
    ("schedule_monthly", "true"),
    ("count_monthly", "1"),
    ("schedule_weekly", "true"),
    ("count_weekly", "2"),
    ("schedule_daily", "false"),
    ("count_daily", "0"),
    ("schedule_hourly", "false"),
    ("count_hourly", "0"),
    ("schedule_boot", "false"),
    ("count_boot", "0"),
];

fn write_if_changed(path: &Path, text: &str) -> Result<bool> {
    if fs::read_to_string(path).is_ok_and(|current| current == text) {
        return Ok(false);
    }
    let parent = path.parent().context("target lacks a parent")?;
    fs::create_dir_all(parent)?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    temporary.write_all(text.as_bytes())?;
    match fs::metadata(path) {
        Ok(previous) => {
            fs::set_permissions(
                temporary.path(),
                fs::Permissions::from_mode(previous.mode() & 0o777),
            )?;
            chown(temporary.path(), Some(previous.uid()), Some(previous.gid()))?;
        }
        Err(_) => fs::set_permissions(temporary.path(), fs::Permissions::from_mode(0o644))?,
    }
    temporary
        .persist(path)
        .with_context(|| format!("replace {}", path.display()))?;
    Ok(true)
}

/// Set `key<separator>value` once per key, keeping every other line in place.
fn set_values(text: &str, values: &[(&str, &str)], separator: &str) -> String {
    let assignment = regex::Regex::new(r"^\s*([\w-]+)\s*=").expect("static regex");
    let mut seen = Vec::new();
    let mut lines = Vec::new();
    for line in text.lines() {
        let key = assignment
            .captures(line)
            .map(|captures| captures[1].to_string());
        match key.and_then(|key| values.iter().find(|(name, _)| *name == key)) {
            None => lines.push(line.to_string()),
            Some((key, value)) if !seen.contains(key) => {
                lines.push(format!("{key}{separator}{value}"));
                seen.push(*key);
            }
            Some(_) => {}
        }
    }
    for (key, value) in values.iter().filter(|(key, _)| !seen.contains(key)) {
        lines.push(format!("{key}{separator}{value}"));
    }
    lines.join("\n") + "\n"
}

fn update_values(path: &Path, values: &[(&str, &str)], separator: &str) -> Result<bool> {
    let text = crate::util::read(path)?;
    write_if_changed(path, &set_values(&text, values, separator))
}

fn install(source: &Path, name: &str, target: impl AsRef<Path>) -> Result<bool> {
    write_if_changed(target.as_ref(), &crate::util::read(source.join(name))?)
}

/// Pin the running Nix build of host-tools and point the root units at it.
fn install_host_tools() -> Result<()> {
    let executable = std::env::current_exe()?;
    let package = executable
        .ancestors()
        .nth(2)
        .filter(|package| package.parent() == Some(Path::new("/nix/store")))
        .with_context(|| {
            format!(
                "{} is not a Nix build; run the host-tools from the Home Manager profile",
                executable.display()
            )
        })?;
    run(
        "/usr/bin/nix-env",
        &["--profile", PROFILE, "--set", crate::util::path(package)?],
    )?;
    let link = Path::new(LIBEXEC);
    let target = PathBuf::from(PROFILE).join("bin/host-tools");
    if fs::read_link(link).is_ok_and(|current| current == target) {
        return Ok(());
    }
    fs::create_dir_all(link.parent().context("libexec lacks a parent")?)?;
    let staged = link.with_extension("new");
    let _ = fs::remove_file(&staged);
    symlink(&target, &staged)?;
    fs::rename(&staged, link)?;
    Ok(())
}

fn install_oom_protection(source: &Path) -> Result<()> {
    install_host_tools()?;
    let unit = "workstation-oom-protect.service";
    install(source, unit, Path::new(SYSTEMD).join(unit))?;
    run("systemctl", &["daemon-reload"])?;
    run("systemctl", &["enable", unit])?;
    run("systemctl", &["restart", unit])
}

fn update_timeshift() -> Result<()> {
    let path = Path::new("/etc/timeshift/timeshift.json");
    let mut config: Value = serde_json::from_str(&crate::util::read(path)?)?;
    let object = config
        .as_object_mut()
        .context("timeshift.json is not an object")?;
    if TIMESHIFT_SCHEDULE
        .iter()
        .any(|(key, value)| object.get(*key).and_then(Value::as_str) != Some(value))
    {
        for (key, value) in TIMESHIFT_SCHEDULE {
            object.insert(key.into(), value.into());
        }
        write_if_changed(path, &(serde_json::to_string_pretty(&config)? + "\n"))?;
    }
    let autosnap = Path::new("/etc/timeshift-autosnap.conf");
    if autosnap.exists() {
        update_values(autosnap, &[("maxSnapshots", "2")], "=")?;
    }
    Ok(())
}

pub fn apply(source: &Path, oom_only: bool) -> Result<()> {
    ensure!(
        unsafe { libc::geteuid() } == 0,
        "run this installer with sudo"
    );
    let source = &source
        .canonicalize()
        .with_context(|| format!("find {}", source.display()))?;
    if oom_only {
        return install_oom_protection(source);
    }
    if output("findmnt", &["-n", "-o", "FSTYPE", "/"])?.trim() != "btrfs" {
        bail!("Arch storage maintenance requires a Btrfs root");
    }
    ensure!(
        Path::new("/usr/lib/systemd/system/btrfs-scrub@.timer").exists(),
        "install btrfs-progs for its native monthly scrub timer"
    );
    let has = |program: &str| Path::new("/usr/bin").join(program).exists();
    let mut timers = vec!["btrfs-scrub@-.timer".to_string()];
    let mut units = vec!["btrfs-space-check"];

    let nix_changed = if has("nix-collect-garbage") {
        units.push("nix-gc");
        update_values(Path::new("/etc/nix/nix.conf"), &NIX_SETTINGS, " = ")?
    } else {
        println!("Nix not installed; skipping Nix GC");
        false
    };
    if has("timeshift") {
        update_timeshift()?;
    } else {
        println!("Timeshift not installed; skipping snapshot retention");
    }
    if has("docker") {
        units.push("docker-builder-prune");
    } else {
        println!("Docker not installed; skipping build cache pruning");
    }
    if has("fail2ban-client") {
        let changed = install(
            source,
            "fail2ban-jail.local",
            "/etc/fail2ban/jail.d/sshd.local",
        )?;
        run("systemctl", &["enable", "fail2ban.service"])?;
        let action = if changed { "restart" } else { "start" };
        run("systemctl", &[action, "fail2ban.service"])?;
    } else {
        println!("fail2ban not installed; skipping SSH brute-force jail");
    }
    if has("pass-cli") {
        let wrapper = Path::new("/usr/local/bin/pass-cli");
        install(source, "pass-cli", wrapper)?;
        fs::set_permissions(wrapper, fs::Permissions::from_mode(0o755))?;
    } else {
        println!("pass-cli not installed; skipping its file-key wrapper");
    }
    if install(
        source,
        "60-ioschedulers.rules",
        "/etc/udev/rules.d/60-ioschedulers.rules",
    )? {
        run("udevadm", &["control", "--reload"])?;
        run(
            "udevadm",
            &["trigger", "--subsystem-match=block", "--action=change"],
        )?;
    }
    install(source, "pam_env.conf", "/etc/security/pam_env.conf")?;
    for name in units {
        for suffix in ["service", "timer"] {
            let unit = format!("{name}.{suffix}");
            install(source, &unit, Path::new(SYSTEMD).join(&unit))?;
        }
        timers.push(format!("{name}.timer"));
    }
    if Path::new("/usr/lib/drkonqi-coredump-processor").exists() {
        install(
            source,
            "drkonqi-coredump-processor.conf",
            Path::new(SYSTEMD).join("drkonqi-coredump-processor@.service.d/collect.conf"),
        )?;
    }
    // Also reloads systemd for the units above.
    install_oom_protection(source)?;
    let sysctl = "/etc/sysctl.d/99-swappiness.conf";
    if install(source, "99-swappiness.conf", sysctl)? {
        run("sysctl", &[&format!("--load={sysctl}")])?;
    }
    let thp = "/etc/tmpfiles.d/thp-defrag.conf";
    if install(source, "thp-defrag.conf", thp)? {
        run("systemd-tmpfiles", &["--create", thp])?;
    }
    if install(
        source,
        "zram-generator.conf",
        "/etc/systemd/zram-generator.conf",
    )? {
        println!("zram capacity changed; it applies after a reboot");
    }
    let journal_changed = install(
        source,
        "journald.conf",
        "/etc/systemd/journald.conf.d/50-maintenance.conf",
    )?;
    let mut enable = vec!["enable", "--now"];
    enable.extend(timers.iter().map(String::as_str));
    run("systemctl", &enable)?;
    if journal_changed {
        run("systemctl", &["restart", "systemd-journald.service"])?;
    }
    if nix_changed {
        run("systemctl", &["try-restart", "nix-daemon.service"])?;
    }
    println!("Enabled maintenance timers: {}", timers.join(", "));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nix_settings_update_once_without_discarding_other_settings() {
        let text = "# local keys\nextra-substituters = https://cache\nmin-free = 1\nmin-free=2\n";
        let updated = set_values(text, &NIX_SETTINGS, " = ");
        assert_eq!(
            updated,
            "# local keys\nextra-substituters = https://cache\nmin-free = 10737418240\n\
             max-free = 21474836480\nauto-optimise-store = true\nfallback = true\nhttp2 = false\n"
        );
        assert_eq!(set_values(&updated, &NIX_SETTINGS, " = "), updated);
    }

    #[test]
    fn shell_style_settings_have_no_spaces_around_equals() {
        assert_eq!(
            set_values(
                "deleteSnapshots=true\nmaxSnapshots = 3\n",
                &[("maxSnapshots", "2")],
                "="
            ),
            "deleteSnapshots=true\nmaxSnapshots=2\n"
        );
    }

    #[test]
    fn unchanged_files_keep_their_inode() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("nested/file.conf");
        assert!(write_if_changed(&path, "a\n").unwrap());
        let inode = fs::metadata(&path).unwrap().ino();
        assert!(!write_if_changed(&path, "a\n").unwrap());
        assert_eq!(fs::metadata(&path).unwrap().ino(), inode);
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o644);
    }
}
