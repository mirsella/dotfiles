//! Owner-operated Hermes service and backup operations.
mod archive;

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    os::unix::{
        fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const TANK_BACKUP_DIRECTORY: &str = "/srv/backup/hermes";
const LEGACY_BACKUP_DIRECTORY: &str = "/var/lib/hermes-backups";
const BACKUP_RETENTION: usize = 4;
const BACKUP_TIMESTAMP_FORMAT: &str = "%Y%m%dT%H%M%S%.9fZ";

#[derive(clap::Subcommand)]
pub enum Operation {
    /// Refresh live sessions after managed instructions or capabilities change.
    RefreshContext {
        #[arg(long)]
        home: PathBuf,
        #[arg(long)]
        revision: String,
    },
    Status,
    Logs,
    Start,
    Stop,
    Restart,
    Backup,
    Restore {
        #[arg(long)]
        archive: PathBuf,
    },
}

fn refresh_context(home: &Path, revision: &str) -> Result<()> {
    ensure!(!revision.is_empty(), "Hermes context revision is empty");
    let lock = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(home.join("managed-context.lock"))?;
    // Gateway and dashboard can start together; publish the revision only once.
    lock.lock()?;
    let marker = home.join("managed-context-revision");
    match fs::read_to_string(&marker) {
        Ok(current) if current == revision => return Ok(()),
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let database = home.join("state.db");
    if database.try_exists()? {
        // Hermes deliberately pins prompts AND tools across process restarts.
        // Clear both derived caches, never transcripts, routing or ended sessions.
        // Keep this schema-coupled adapter explicit: a changed schema must fail
        // startup rather than silently keep obsolete instructions/capabilities.
        let output = Command::new("sqlite3")
            .args(["-bail", "-cmd", ".timeout 5000"])
            .arg(&database)
            .arg("BEGIN IMMEDIATE; UPDATE sessions SET system_prompt = NULL, system_prompt_hash = NULL, tool_names = NULL WHERE ended_at IS NULL AND (system_prompt IS NOT NULL OR system_prompt_hash IS NOT NULL OR tool_names IS NOT NULL); SELECT changes(); COMMIT;")
            .output()
            .context("Cannot refresh Hermes context caches")?;
        ensure!(
            output.status.success(),
            "Hermes context refresh failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
        let count: usize = String::from_utf8(output.stdout)?.trim().parse()?;
        println!(
            "Refreshed cached instructions and tools for {count} live Hermes sessions; messages preserved"
        );
    }
    crate::util::atomic_write(&marker, revision.as_bytes())?;
    Ok(())
}

fn fill_defaults(current: &mut Value, defaults: &Value) -> bool {
    let (Some(current), Some(defaults)) = (current.as_object_mut(), defaults.as_object()) else {
        return false;
    };
    let mut changed = false;
    for (key, value) in defaults {
        if let Some(existing) = current.get_mut(key) {
            changed |= fill_defaults(existing, value);
        } else {
            current.insert(key.clone(), value.clone());
            changed = true;
        }
    }
    changed
}

pub fn configure(config: &Path, defaults: &Path) -> Result<()> {
    // Nix owns directory creation/ownership. Run as the service user and seed
    // only missing settings, without walking or rewriting unrelated state.
    let (mut current, missing): (Value, _) = match fs::read(config) {
        Ok(bytes) => (serde_yaml::from_slice(&bytes)?, false),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (json!({}), true),
        Err(error) => return Err(error.into()),
    };
    ensure!(
        current.is_object(),
        "Hermes configuration must be an object"
    );
    let defaults: Value = serde_json::from_slice(&fs::read(defaults)?)?;
    ensure!(defaults.is_object(), "Hermes defaults must be an object");
    if fill_defaults(&mut current, &defaults) || missing {
        crate::util::atomic_write(config, serde_yaml::to_string(&current)?.as_bytes())?;
    }
    Ok(())
}

fn worker_units(text: &str) -> Result<Vec<String>> {
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            let unit = line
                .split_whitespace()
                .next()
                .context("Missing worker scope name")?;
            ensure!(
                unit.starts_with("hermes-worker-")
                    && unit.ends_with(".scope")
                    && unit
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte)),
                "Unexpected Hermes worker scope: {unit}"
            );
            Ok(unit.to_owned())
        })
        .collect()
}

fn stop_workers(user: &str, uid: u32) -> Result<()> {
    let user_systemctl = || {
        let mut command = Command::new("runuser");
        command
            .args(["-u", user, "--", "systemctl", "--user"])
            .env("XDG_RUNTIME_DIR", format!("/run/user/{uid}"))
            .env(
                "DBUS_SESSION_BUS_ADDRESS",
                format!("unix:path=/run/user/{uid}/bus"),
            );
        command
    };
    let output = user_systemctl()
        .args([
            "list-units",
            "--no-legend",
            "--plain",
            "--no-pager",
            "--type=scope",
            "--state=active",
            "hermes-worker-*.scope",
        ])
        .stderr(Stdio::inherit())
        .output()?;
    ensure!(
        output.status.success(),
        "Cannot discover Hermes worker scopes: {}",
        output.status
    );
    let units = worker_units(&String::from_utf8(output.stdout)?)?;
    if !units.is_empty() {
        ensure!(
            user_systemctl()
                .arg("stop")
                .args(&units)
                .status()?
                .success(),
            "Hermes worker scopes could not stop"
        );
    }
    Ok(())
}

fn valid_environment_key(key: &str) -> bool {
    let mut bytes = key.bytes();
    bytes
        .next()
        .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

pub(crate) fn parse_environment(text: &str) -> Result<BTreeMap<String, String>> {
    text.lines()
        .filter(|line| !line.trim().is_empty() && !line.trim_start().starts_with('#'))
        .map(|line| {
            let (key, value) = line
                .split_once('=')
                .context("Malformed saved environment")?;
            let key = key.trim().strip_prefix("export ").unwrap_or(key.trim());
            ensure!(valid_environment_key(key), "Malformed environment key");
            Ok((
                key.to_string(),
                value.trim().trim_matches(['\'', '"']).to_string(),
            ))
        })
        .collect()
}

// Pair effectful stops with recovery, including partially failed stops.
fn with_service_recovery(
    operation: impl FnOnce() -> Result<()>,
    restart: impl FnOnce() -> Result<()>,
) -> Result<()> {
    match (operation(), restart()) {
        (result, Ok(())) => result,
        (Ok(_), Err(error)) => Err(error.context("Service recovery failed")),
        (Err(error), Err(recovery)) => {
            Err(error.context(format!("Service recovery also failed: {recovery:#}")))
        }
    }
}

fn operation_lock() -> Result<fs::File> {
    let file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open("/run/lock/hermes-operations.lock")?;
    use std::os::unix::fs::MetadataExt;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.uid() == 0 && metadata.mode() & 0o077 == 0,
        "Hermes operation lock must be a private root-owned file"
    );
    match file.try_lock() {
        Ok(()) => {}
        Err(fs::TryLockError::WouldBlock) => {
            bail!("Another Hermes lifecycle/backup/restore operation is running");
        }
        Err(fs::TryLockError::Error(error)) => {
            return Err(error).context("Cannot lock Hermes lifecycle operations");
        }
    }
    Ok(file)
}

fn require_backup_mount() -> Result<()> {
    crate::util::run(
        "findmnt",
        &[
            "--noheadings",
            "--source",
            "backups/data",
            "--mountpoint",
            "/srv/backup",
        ],
    )
    .context("Backup dataset is not mounted at /srv/backup")
}

fn prune_backups(current: &Path) -> Result<()> {
    let directory = current.parent().context("Backup has no parent directory")?;
    let current = current.file_name().context("Backup has no file name")?;
    let mut archives = Vec::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let name = entry.file_name();
        if name == current {
            continue;
        }
        let timestamp = name
            .to_str()
            .and_then(|name| name.strip_prefix("hermes-")?.strip_suffix(".tar.gz"))
            .and_then(|timestamp| {
                chrono::NaiveDateTime::parse_from_str(timestamp, BACKUP_TIMESTAMP_FORMAT).ok()
            });
        if let Some(timestamp) = timestamp {
            archives.push((timestamp, name));
        }
    }
    archives.sort_unstable();
    let excess = archives.len().saturating_sub(BACKUP_RETENTION - 1);
    for (_, name) in archives.into_iter().take(excess) {
        fs::remove_file(directory.join(name))?;
    }
    Ok(())
}

pub fn operations(action: Operation) -> Result<()> {
    const UNITS: [&str; 3] = [
        "hermes-agent.service",
        "hermes-browser-control.service",
        "camofox-browser.service",
    ];
    let systemctl = |action: &str, units: &[&str]| -> Result<()> {
        let status = Command::new("systemctl")
            .arg(action)
            .args(units)
            .status()
            .with_context(|| format!("Cannot run systemctl {action}"))?;
        ensure!(
            status.success(),
            "systemctl {action} {units:?} exited {status}"
        );
        Ok(())
    };
    if let Operation::RefreshContext { home, revision } = &action {
        return refresh_context(home, revision);
    }
    if matches!(action, Operation::Status) {
        return systemctl("status", &UNITS);
    }
    if matches!(action, Operation::Logs) {
        let mut command = Command::new("journalctl");
        command.arg("--follow");
        for unit in UNITS {
            command.arg("--unit").arg(unit);
        }
        return Err(command.exec().into());
    }
    ensure!(
        unsafe { libc::geteuid() } == 0,
        "Lifecycle operations require the administrator"
    );
    let _operation_lock = operation_lock()?;
    let worker_owner = || -> Result<(String, u32)> {
        let user = crate::util::output(
            "systemctl",
            &["show", "hermes-agent.service", "--property=User", "--value"],
        )?;
        let user = user.trim();
        ensure!(!user.is_empty(), "Hermes unit has no service user");
        let uid = crate::util::output("id", &["-u", user])?
            .trim()
            .parse::<u32>()
            .context("Invalid Hermes service UID")?;
        Ok((user.to_owned(), uid))
    };
    let stop = |(user, uid): &(String, u32)| -> Result<()> {
        systemctl("stop", &UNITS)?;
        // Stop native detached worker scopes, never the owner's user manager.
        stop_workers(user, *uid)
    };
    match action {
        Operation::Start => systemctl("start", &UNITS),
        Operation::Stop => stop(&worker_owner()?),
        Operation::Restart => {
            let owner = worker_owner()?;
            with_service_recovery(|| stop(&owner), || systemctl("start", &UNITS))
        }
        Operation::Backup => {
            require_backup_mount()?;
            let owner = worker_owner()?;
            let directory = Path::new(TANK_BACKUP_DIRECTORY);
            fs::DirBuilder::new()
                .mode(0o700)
                .recursive(true)
                .create(directory)?;
            fs::set_permissions(directory, fs::Permissions::from_mode(0o700))?;
            let name = format!(
                "hermes-{}.tar.gz",
                chrono::Utc::now().format(BACKUP_TIMESTAMP_FORMAT)
            );
            let final_path = directory.join(name);
            let mut previously_active = Vec::new();
            for unit in UNITS {
                let status = Command::new("systemctl")
                    .args(["is-active", "--quiet"])
                    .arg(unit)
                    .status()?;
                match status.code() {
                    Some(0) => previously_active.push(unit),
                    Some(3) => {} // Known unit, not active.
                    _ => bail!("Cannot determine backup service state for {unit}: {status}"),
                }
            }
            // Prepare the private destination before changing service state.
            let (mut file, temporary) = tempfile::Builder::new()
                .prefix("hermes-")
                .suffix(".tar.gz.partial")
                .tempfile_in(directory)?
                .keep()?;
            with_service_recovery(
                || {
                    stop(&owner)?;
                    archive::write(Path::new("/var/lib"), &mut file)
                },
                || {
                    if !previously_active.is_empty() {
                        systemctl("start", &previously_active)?;
                    }
                    Ok(())
                },
            )
            .with_context(|| {
                format!(
                    "Backup failed; partial archive retained at {}",
                    temporary.display()
                )
            })?;
            // Integrity checking needs only the archive, not stopped services.
            // Validate the same file tar wrote before publishing its name.
            file.sync_all()?;
            archive::validate(&mut file).with_context(|| {
                format!(
                    "Backup cannot be restored; partial archive retained at {}",
                    temporary.display()
                )
            })?;
            // Publish atomically without replacing an existing backup, even
            // across a clock adjustment or simultaneous administrator run.
            fs::hard_link(&temporary, &final_path)?;
            fs::remove_file(temporary)?;
            fs::File::open(directory)?.sync_all()?;
            prune_backups(&final_path).with_context(|| {
                format!(
                    "Backup saved at {}, but retention failed",
                    final_path.display()
                )
            })?;
            println!("Private backup: {}", final_path.display());
            Ok(())
        }
        Operation::Restore { archive } => {
            let archive = archive.canonicalize()?;
            if archive.starts_with(TANK_BACKUP_DIRECTORY) {
                require_backup_mount()?;
            } else {
                ensure!(
                    archive.starts_with(LEGACY_BACKUP_DIRECTORY),
                    "Restore archives must be in a root-only Hermes backup directory"
                );
            }
            // Validate and extract before stopping anything. Replace complete
            // directories, rather than merging old files into the live state.
            let staged = archive::stage(&archive, Path::new("/var/lib"))?;
            stop(&worker_owner()?)?;
            let previous = archive::replace(Path::new("/var/lib"), staged)?;
            println!(
                "State restored; previous state retained at {}. Rebuild the reviewed flake to reinstall managed configuration, then explicitly start services.",
                previous.display()
            );
            Ok(())
        }
        Operation::Status | Operation::Logs | Operation::RefreshContext { .. } => {
            unreachable!("non-administrative operations returned before the administrator lock")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn context_refresh_only_invalidates_live_caches_when_the_revision_changes() {
        let directory = tempfile::tempdir().unwrap();
        let home = directory.path();
        let database = home.join("state.db");
        let sql = |query: &str| {
            let output = Command::new("sqlite3")
                .arg(&database)
                .arg(query)
                .output()
                .unwrap();
            assert!(output.status.success(), "{:?}", output.stderr);
            String::from_utf8(output.stdout).unwrap()
        };
        sql(
            "CREATE TABLE sessions (id TEXT PRIMARY KEY, ended_at REAL, system_prompt TEXT, system_prompt_hash TEXT, tool_names TEXT); CREATE TABLE messages (session_id TEXT, content TEXT); INSERT INTO sessions VALUES ('live', NULL, 'old', 'hash', 'tools'), ('ended', 1, 'old', 'hash', 'tools'); INSERT INTO messages VALUES ('live', 'keep this conversation');",
        );
        refresh_context(home, "first").unwrap();
        assert_eq!(
            sql("SELECT id FROM sessions WHERE system_prompt IS NOT NULL;"),
            "ended\n"
        );
        assert_eq!(
            sql(
                "SELECT count(*) FROM sessions WHERE id = 'live' AND system_prompt_hash IS NULL AND tool_names IS NULL;"
            ),
            "1\n"
        );
        assert_eq!(
            sql("SELECT content FROM messages;"),
            "keep this conversation\n"
        );
        sql(
            "UPDATE sessions SET system_prompt = 'fresh', system_prompt_hash = 'fresh-hash', tool_names = 'fresh-tools' WHERE id = 'live';",
        );
        refresh_context(home, "first").unwrap();
        assert_eq!(
            sql("SELECT system_prompt FROM sessions WHERE id = 'live';"),
            "fresh\n"
        );
        refresh_context(home, "second").unwrap();
        assert_eq!(
            sql(
                "SELECT count(*) FROM sessions WHERE id = 'live' AND system_prompt IS NULL AND tool_names IS NULL;"
            ),
            "1\n"
        );
        assert_eq!(
            sql("SELECT content FROM messages;"),
            "keep this conversation\n"
        );
        assert_eq!(
            fs::read_to_string(home.join("managed-context-revision")).unwrap(),
            "second"
        );
    }

    #[test]
    fn context_refresh_handles_first_boot_and_does_not_acknowledge_schema_errors() {
        let directory = tempfile::tempdir().unwrap();
        let home = directory.path();
        refresh_context(home, "first").unwrap();
        fs::write(home.join("state.db"), b"not a database").unwrap();
        assert!(refresh_context(home, "second").is_err());
        assert_eq!(
            fs::read_to_string(home.join("managed-context-revision")).unwrap(),
            "first"
        );
        assert!(refresh_context(home, "").is_err());
    }

    #[test]
    fn backup_retention_keeps_only_the_newest_complete_archives() {
        let directory = tempfile::tempdir().unwrap();
        for index in 0..16 {
            fs::write(
                directory
                    .path()
                    .join(format!("hermes-20261009T{index:06}.000000000Z.tar.gz")),
                b"archive",
            )
            .unwrap();
        }
        fs::write(
            directory.path().join("hermes-999.tar.gz.partial"),
            b"partial",
        )
        .unwrap();
        fs::write(directory.path().join("unrelated.tar.gz"), b"unrelated").unwrap();
        fs::write(
            directory.path().join("hermes-not-a-backup.tar.gz"),
            b"unrelated",
        )
        .unwrap();
        fs::create_dir(
            directory
                .path()
                .join("hermes-20261010T000000.000000000Z.tar.gz"),
        )
        .unwrap();
        std::os::unix::fs::symlink(
            "unrelated.tar.gz",
            directory
                .path()
                .join("hermes-20261011T000000.000000000Z.tar.gz"),
        )
        .unwrap();

        prune_backups(
            &directory
                .path()
                .join("hermes-20261009T000015.000000000Z.tar.gz"),
        )
        .unwrap();

        let remaining = fs::read_dir(directory.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(remaining.len(), 9);
        assert!(remaining.contains("hermes-20261009T000012.000000000Z.tar.gz"));
        assert!(remaining.contains("hermes-20261009T000015.000000000Z.tar.gz"));
        assert!(!remaining.contains("hermes-20261009T000000.000000000Z.tar.gz"));
        assert!(!remaining.contains("hermes-20261009T000001.000000000Z.tar.gz"));
        assert!(!remaining.contains("hermes-20261009T000011.000000000Z.tar.gz"));
        assert!(remaining.contains("hermes-999.tar.gz.partial"));
        assert!(remaining.contains("unrelated.tar.gz"));
        assert!(remaining.contains("hermes-not-a-backup.tar.gz"));
        assert!(remaining.contains("hermes-20261010T000000.000000000Z.tar.gz"));
        assert!(remaining.contains("hermes-20261011T000000.000000000Z.tar.gz"));
    }

    #[test]
    fn backup_retention_preserves_current_archive_after_clock_moves_backwards() {
        let directory = tempfile::tempdir().unwrap();
        for index in 0..16 {
            fs::write(
                directory
                    .path()
                    .join(format!("hermes-20261009T{index:06}.000000000Z.tar.gz")),
                b"archive",
            )
            .unwrap();
        }
        let current = directory
            .path()
            .join("hermes-20261009T000000.000000000Z.tar.gz");
        prune_backups(&current).unwrap();
        assert!(current.exists());
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 4);
        assert!(
            !directory
                .path()
                .join("hermes-20261009T000001.000000000Z.tar.gz")
                .exists()
        );
        assert!(
            !directory
                .path()
                .join("hermes-20261009T000002.000000000Z.tar.gz")
                .exists()
        );
        assert!(
            directory
                .path()
                .join("hermes-20261009T000015.000000000Z.tar.gz")
                .exists()
        );
    }

    #[test]
    fn defaults_preserve_runtime_model_and_other_owner_settings() {
        let mut settings =
            json!({"model":{"default":"chosen","provider":"openai-codex"},"custom":true});
        assert!(fill_defaults(
            &mut settings,
            &json!({"model":{"default":"seed","provider":"opencode-go"},"browser":{"backend":"browserbase"}})
        ));
        assert_eq!(settings["model"]["default"], "chosen");
        assert_eq!(settings["model"]["provider"], "openai-codex");
        assert_eq!(settings["custom"], true);
        assert_eq!(settings["browser"]["backend"], "browserbase");
        assert!(!fill_defaults(
            &mut settings,
            &json!({"model":{"default":"seed"}})
        ));
    }

    #[test]
    fn worker_quiescing_never_selects_the_owner_manager_or_other_services() {
        assert_eq!(worker_units("hermes-worker-cron-123.scope loaded active running job\nhermes-worker-kanban-4.scope loaded active running task\n").unwrap().len(), 2);
        for unit in [
            "user@1000.service",
            "sleev-gateway.service",
            "unrelated.scope",
            "hermes-worker-123.scope;evil",
        ] {
            assert!(worker_units(unit).is_err());
        }
    }

    #[test]
    fn configuration_seeding_preserves_owner_settings_and_does_not_rewrite_unchanged_files() {
        use std::os::unix::fs::MetadataExt;
        let directory = tempfile::tempdir().unwrap();
        let config = directory.path().join("config.yaml");
        let defaults = directory.path().join("defaults.json");
        fs::write(&defaults, br#"{"model":{"provider":"opencode-go","default":"seed"},"browser":{"backend":"browserbase"}}"#).unwrap();
        fs::write(
            &config,
            "model:\n  provider: openai-codex\n  default: chosen\n",
        )
        .unwrap();
        configure(&config, &defaults).unwrap();
        let settings: Value = serde_yaml::from_slice(&fs::read(&config).unwrap()).unwrap();
        assert_eq!(settings["model"]["default"], "chosen");
        assert_eq!(settings["browser"]["backend"], "browserbase");
        let config_file = fs::File::open(&config).unwrap();
        configure(&config, &defaults).unwrap();
        assert_eq!(
            fs::metadata(&config).unwrap().ino(),
            config_file.metadata().unwrap().ino()
        );
        assert_eq!(fs::metadata(&config).unwrap().mode() & 0o777, 0o600);
        fs::remove_file(&config).unwrap();
        configure(&config, &defaults).unwrap();
        let seeded: Value = serde_yaml::from_slice(&fs::read(&config).unwrap()).unwrap();
        assert_eq!(seeded["model"]["default"], "seed");
        let before = fs::read(&config).unwrap();
        fs::write(&defaults, b"[]").unwrap();
        assert!(configure(&config, &defaults).is_err());
        assert_eq!(fs::read(&config).unwrap(), before);
    }

    #[test]
    fn backup_restores_services_after_failed_stop_or_archive() {
        use std::cell::RefCell;
        for failed_step in ["stop", "archive", "restart"] {
            let calls = RefCell::new(Vec::new());
            let step = |name| {
                calls.borrow_mut().push(name);
                ensure!(name != failed_step, "{name} failed");
                Ok(())
            };
            assert!(
                with_service_recovery(
                    || {
                        step("stop")?;
                        step("archive")
                    },
                    || step("restart"),
                )
                .is_err()
            );
            assert_eq!(calls.borrow().last(), Some(&"restart"));
            assert_eq!(calls.borrow().contains(&"archive"), failed_step != "stop");
        }
        let error =
            with_service_recovery(|| bail!("stop failed"), || bail!("restart failed")).unwrap_err();
        let diagnostic = format!("{error:#}");
        assert!(diagnostic.contains("stop failed") && diagnostic.contains("restart failed"));
    }

    #[test]
    fn restart_recovers_after_worker_stop_failure_and_preserves_recovery_errors() {
        use std::cell::Cell;
        for recovery_fails in [false, true] {
            let running = Cell::new(true);
            let error = with_service_recovery(
                || {
                    running.set(false);
                    bail!("worker stop failed");
                },
                || {
                    ensure!(!recovery_fails, "unit start failed");
                    running.set(true);
                    Ok(())
                },
            )
            .unwrap_err();
            assert_eq!(running.get(), !recovery_fails);
            let diagnostic = format!("{error:#}");
            assert!(diagnostic.contains("worker stop failed"));
            assert_eq!(diagnostic.contains("unit start failed"), recovery_fails);
        }
    }
}
