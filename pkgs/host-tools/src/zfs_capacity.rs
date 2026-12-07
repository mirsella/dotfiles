use crate::{maintenance, monitoring, util};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

const ROOT_FILESYSTEM: &str = "root filesystem (/)";

#[derive(Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
struct Thresholds {
    warning_percent: u8,
    critical_percent: u8,
}

impl Thresholds {
    fn validate(self) -> Result<()> {
        ensure!(
            self.warning_percent >= 5
                && self.warning_percent < self.critical_percent
                && self.critical_percent < 100,
            "capacity thresholds must satisfy 5 <= warning < critical < 100"
        );
        Ok(())
    }

    fn description(self) -> String {
        format!(
            "Warning threshold: {}%; critical threshold: {}%.",
            self.warning_percent, self.critical_percent
        )
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    zfs: PathBuf,
    pools: Vec<String>,
    warning_percent: u8,
    critical_percent: u8,
    root_filesystem: Option<Thresholds>,
    reminder_hours: u16,
    key_file: PathBuf,
    recipient: String,
}

impl Config {
    fn pool_thresholds(&self) -> Thresholds {
        Thresholds {
            warning_percent: self.warning_percent,
            critical_percent: self.critical_percent,
        }
    }

    fn thresholds(&self, target: &str) -> Result<Thresholds> {
        if target == ROOT_FILESYSTEM {
            self.root_filesystem.context("missing root thresholds")
        } else {
            Ok(self.pool_thresholds())
        }
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            self.zfs.is_absolute(),
            "zfs program must be an absolute path"
        );
        self.pool_thresholds().validate()?;
        if let Some(thresholds) = self.root_filesystem {
            thresholds.validate().context("root filesystem")?;
        }
        ensure!(
            (1..=168).contains(&self.reminder_hours),
            "invalid reminder interval"
        );
        ensure!(!self.pools.is_empty(), "no pools configured");
        let mut names = BTreeSet::new();
        for pool in &self.pools {
            ensure!(
                pool.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
                    && pool
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"_-.:".contains(&c))
                    && names.insert(pool),
                "invalid or duplicate pool name: {pool}"
            );
        }
        ensure!(!self.recipient.trim().is_empty(), "empty email recipient");
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
enum Level {
    #[default]
    Normal,
    Warning,
    Critical,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Alert {
    level: Level,
    last_sent: Option<u64>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct State {
    #[serde(rename = "pools")]
    targets: BTreeMap<String, Alert>,
}

#[derive(Clone, Copy, Debug)]
struct Usage {
    used: u64,
    available: u64,
}

impl Usage {
    fn filesystem(stats: &libc::statvfs) -> Result<Self> {
        // Match df's used/(used+available), excluding reserved free blocks.
        let used = stats
            .f_blocks
            .checked_sub(stats.f_bfree)
            .and_then(|blocks| blocks.checked_mul(stats.f_frsize))
            .context("invalid filesystem used-byte count")?;
        let available = maintenance::available_bytes(stats)?;
        ensure!(
            used != 0 || available != 0,
            "zero usable filesystem capacity"
        );
        Ok(Self { used, available })
    }

    fn parse(text: &str) -> Result<Self> {
        let mut values = BTreeMap::new();
        for line in text.lines() {
            let (property, value) = line.split_once('\t').context("invalid zfs capacity row")?;
            ensure!(
                matches!(property, "used" | "available"),
                "unexpected capacity property"
            );
            ensure!(
                values.insert(property, value.parse::<u64>()?).is_none(),
                "duplicate capacity property"
            );
        }
        let result = Self {
            used: *values.get("used").context("missing used capacity")?,
            available: *values
                .get("available")
                .context("missing available capacity")?,
        };
        ensure!(
            result.used != 0 || result.available != 0,
            "zero usable pool capacity"
        );
        Ok(result)
    }

    fn basis_points(self) -> u128 {
        u128::from(self.used) * 10_000 / (u128::from(self.used) + u128::from(self.available))
    }

    fn description(self, target: &str) -> String {
        format!(
            "{target}: {:.1}% used; {:.1} GB used, {:.1} GB available",
            self.basis_points() as f64 / 100.0,
            self.used as f64 / 1e9,
            self.available as f64 / 1e9,
        )
    }
}

fn level(usage: Usage, previous: Level, warning: u8, critical: u8) -> Level {
    let percent = usage.basis_points();
    if percent >= u128::from(critical) * 100
        || (previous == Level::Critical && percent >= u128::from(critical - 5) * 100)
    {
        Level::Critical
    } else if percent >= u128::from(warning) * 100
        || (previous != Level::Normal && percent >= u128::from(warning - 5) * 100)
    {
        Level::Warning
    } else {
        Level::Normal
    }
}

fn check(
    config: &Config,
    host: &str,
    target: &str,
    usage: Usage,
    previous: Alert,
    now: u64,
    send: impl FnOnce(&str, &str) -> Result<()>,
) -> Result<Alert> {
    let thresholds = config.thresholds(target)?;
    let next = level(
        usage,
        previous.level,
        thresholds.warning_percent,
        thresholds.critical_percent,
    );
    let mut result = Alert {
        level: next,
        ..previous
    };
    if next == Level::Normal {
        return Ok(result);
    }
    let due = previous.last_sent.is_none_or(|last| {
        if last > now {
            eprintln!(
                "Capacity notification clock moved backwards for {target}; refreshing its reminder."
            );
            true
        } else {
            now - last >= u64::from(config.reminder_hours) * 3600
        }
    });
    if next > previous.level || due {
        let summary = format!("{host}: {target} capacity {next:?}");
        let details = if target == ROOT_FILESYSTEM {
            "Automatic upgrades require at least 30 GiB available on /."
        } else {
            "Usage includes all child datasets, snapshots and reservations."
        };
        let body = format!(
            "{}\n\n{}\n\
             {details} \
             Alert levels clear five percentage points below their threshold.\n\
             Free space or review retention before storage fills. \
             This monitor never deletes data or changes retention.",
            usage.description(target),
            thresholds.description(),
        );
        send(&summary, &body)?;
        result.last_sent = Some(now);
    }
    Ok(result)
}

fn check_targets<'a>(
    targets: impl IntoIterator<Item = &'a str>,
    mut check: impl FnMut(&str) -> Result<()>,
) -> Result<()> {
    let mut failures = Vec::new();
    for target in targets {
        if let Err(error) = check(target) {
            failures.push(format!("{target}: {error:#}"));
        }
    }
    ensure!(
        failures.is_empty(),
        "capacity checks failed:\n{}",
        failures.join("\n")
    );
    Ok(())
}

pub fn run(config: &Path, test: bool) -> Result<()> {
    let config: Config = serde_json::from_str(&util::read(config)?)?;
    config.validate()?;
    let directory =
        PathBuf::from(env::var("STATE_DIRECTORY").context("STATE_DIRECTORY is required")?);
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(directory.join("lock"))?;
    lock.lock()?;
    let path = directory.join("state.json");
    let mut state: State = match fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes).context("invalid capacity alert state")?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => State::default(),
        Err(error) => return Err(error.into()),
    };
    let host = util::read("/proc/sys/kernel/hostname")?.trim().to_owned();
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let mut report = Vec::new();
    let targets = config
        .pools
        .iter()
        .map(String::as_str)
        .chain(config.root_filesystem.map(|_| ROOT_FILESYSTEM));
    check_targets(targets, |target| {
        let usage = if target == ROOT_FILESYSTEM {
            Usage::filesystem(&maintenance::statvfs(Path::new("/"))?)?
        } else {
            let raw = util::output(
                config.zfs.to_str().context("invalid zfs path")?,
                &[
                    "get",
                    "-Hp",
                    "-o",
                    "property,value",
                    "used,available",
                    target,
                ],
            )?;
            Usage::parse(&raw)?
        };
        let description = usage.description(target);
        println!("{description}");
        if test {
            let thresholds = config.thresholds(target)?;
            report.push(format!("{description}\n{}", thresholds.description()));
            return Ok(());
        }
        let previous = state.targets.get(target).copied().unwrap_or_default();
        let next = check(
            &config,
            &host,
            target,
            usage,
            previous,
            now,
            |subject, body| monitoring::mail(&config.key_file, &config.recipient, subject, body),
        )?;
        if state.targets.get(target) != Some(&next) {
            let mut updated = state.clone();
            updated.targets.insert(target.to_owned(), next);
            util::atomic_write(&path, &serde_json::to_vec(&updated)?)?;
            state = updated;
        }
        Ok(())
    })?;
    if test {
        monitoring::mail(
            &config.key_file,
            &config.recipient,
            &format!("{host}: storage capacity alert delivery test"),
            &format!(
                "Capacity alert delivery test.\n\n{}\n\n\
                Checked every five minutes; \
                persistent alerts repeat every {} hours. Test did not change alert state.",
                report.join("\n\n"),
                config.reminder_hours
            ),
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn config() -> Config {
        Config {
            zfs: "/bin/zfs".into(),
            pools: vec!["backups".into()],
            warning_percent: 75,
            critical_percent: 80,
            root_filesystem: None,
            reminder_hours: 24,
            key_file: "/key".into(),
            recipient: "owner@example.com".into(),
        }
    }
    fn usage(percent: u64) -> Usage {
        Usage {
            used: percent,
            available: 100 - percent,
        }
    }

    #[test]
    fn parses_exact_machine_properties_and_rejects_invalid_data() {
        assert_eq!(
            Usage::parse("available\t25\nused\t75\n")
                .unwrap()
                .basis_points(),
            7500
        );
        for bad in [
            "",
            "used\t0\navailable\t0",
            "used\t1\nused\t2\navailable\t3",
            "used\t1",
            "used\t1\navailable\tbad",
            "used\t1\navailable\t3\nquota\t4",
        ] {
            assert!(Usage::parse(bad).is_err(), "{bad}");
        }
        assert_eq!(
            Usage {
                used: u64::MAX,
                available: u64::MAX
            }
            .basis_points(),
            5000
        );
    }
    #[test]
    fn thresholds_and_hysteresis_are_explicit() {
        for (before, percent, after) in [
            (Level::Normal, 74, Level::Normal),
            (Level::Normal, 75, Level::Warning),
            (Level::Warning, 80, Level::Critical),
            (Level::Critical, 79, Level::Critical),
            (Level::Critical, 75, Level::Critical),
            (Level::Critical, 74, Level::Warning),
            (Level::Warning, 70, Level::Warning),
            (Level::Warning, 69, Level::Normal),
        ] {
            assert_eq!(level(usage(percent), before, 75, 80), after);
        }
    }

    #[test]
    fn root_uses_df_capacity_and_independent_thresholds() -> Result<()> {
        let c = Config {
            root_filesystem: Some(Thresholds {
                warning_percent: 70,
                critical_percent: 90,
            }),
            ..config()
        };
        // 10 free blocks are reserved; 70 of the 100 usable blocks are used.
        // statvfs contains only integer fields, all of which permit zero.
        let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
        stats.f_blocks = 110;
        stats.f_bfree = 40;
        stats.f_bavail = 30;
        stats.f_frsize = 4096;
        let root = Usage::filesystem(&stats)?;
        assert_eq!(root.basis_points(), 7000);
        assert_eq!(root.used, 70 * 4096);
        assert_eq!(root.available, 30 * 4096);
        let warning = check(
            &c,
            "host",
            ROOT_FILESYSTEM,
            root,
            Alert::default(),
            100,
            |subject, body| {
                assert!(subject.contains("root filesystem (/) capacity Warning"));
                assert!(body.contains("Warning threshold: 70%; critical threshold: 90%."));
                Ok(())
            },
        )?;
        assert_eq!(warning.level, Level::Warning);
        assert_eq!(
            check(&c, "host", "tank", root, Alert::default(), 100, |_, _| {
                panic!("root threshold applied to tank")
            })?
            .level,
            Level::Normal
        );
        assert_eq!(
            check(
                &c,
                "host",
                ROOT_FILESYSTEM,
                usage(89),
                warning,
                200,
                |_, _| { panic!("warning escalated before 90%") }
            )?
            .level,
            Level::Warning
        );
        assert_eq!(
            check(
                &c,
                "host",
                ROOT_FILESYSTEM,
                usage(90),
                warning,
                300,
                |subject, _| {
                    assert!(subject.contains("Critical"));
                    Ok(())
                }
            )?
            .level,
            Level::Critical
        );
        Ok(())
    }
    #[test]
    fn sends_crossings_escalations_and_daily_reminders_not_every_poll() -> Result<()> {
        let c = config();
        let first = check(
            &c,
            "host",
            "backups",
            usage(75),
            Alert::default(),
            100,
            |subject, body| {
                assert!(subject.contains("Warning"));
                assert!(body.contains("snapshots"));
                Ok(())
            },
        )?;
        assert_eq!(first.last_sent, Some(100));
        let unchanged = check(&c, "host", "backups", usage(76), first, 200, |_, _| {
            panic!("duplicate warning")
        })?;
        assert_eq!(unchanged, first);
        let escalated = check(
            &c,
            "host",
            "backups",
            usage(80),
            unchanged,
            300,
            |subject, _| {
                assert!(subject.contains("Critical"));
                Ok(())
            },
        )?;
        let reminded = check(
            &c,
            "host",
            "backups",
            usage(81),
            escalated,
            300 + 86400,
            |_, _| Ok(()),
        )?;
        assert_eq!(reminded.last_sent, Some(86700));
        let clear = check(&c, "host", "backups", usage(69), reminded, 86800, |_, _| {
            panic!("recovery spam")
        })?;
        assert_eq!(clear.level, Level::Normal);
        check(
            &c,
            "host",
            "backups",
            usage(75),
            clear,
            86900,
            |_, _| Ok(()),
        )?;
        Ok(())
    }
    #[test]
    fn failed_delivery_does_not_acknowledge_an_alert() {
        let previous = Alert::default();
        assert!(
            check(
                &config(),
                "host",
                "backups",
                usage(80),
                previous,
                100,
                |_, _| anyhow::bail!("delivery failed")
            )
            .is_err()
        );
        assert_eq!(previous.last_sent, None);
    }
    #[test]
    fn unavailable_pool_does_not_suppress_healthy_pool_alerts() {
        let c = Config {
            pools: vec!["backups".into(), "fast".into()],
            ..config()
        };
        let mut state = State::default();
        let mut messages = Vec::new();
        let result = check_targets(c.pools.iter().map(String::as_str), |pool| {
            ensure!(pool != "backups", "pool unavailable");
            let next = check(
                &c,
                "host",
                pool,
                usage(80),
                state.targets.get(pool).copied().unwrap_or_default(),
                100,
                |subject, _| {
                    messages.push(subject.to_owned());
                    Ok(())
                },
            )?;
            state.targets.insert(pool.to_owned(), next);
            Ok(())
        });
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("backups: pool unavailable")
        );
        assert_eq!(messages, ["host: fast capacity Critical"]);
        assert!(!state.targets.contains_key("backups"));
        assert_eq!(state.targets["fast"].last_sent, Some(100));
    }
    #[test]
    fn rejects_bad_configuration_and_refreshes_after_clock_rollback() -> Result<()> {
        let mut c = config();
        c.validate()?;
        c.pools.push("backups".into());
        assert!(c.validate().is_err());
        c.pools = vec!["--all".into()];
        assert!(c.validate().is_err());
        c = config();
        c.warning_percent = 80;
        assert!(c.validate().is_err());
        let previous = Alert {
            level: Level::Warning,
            last_sent: Some(200),
        };
        let refreshed = check(
            &config(),
            "host",
            "backups",
            usage(76),
            previous,
            100,
            |_, _| Ok(()),
        )?;
        assert_eq!(refreshed.last_sent, Some(100));
        Ok(())
    }
}
