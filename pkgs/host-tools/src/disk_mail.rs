//! Short emails for smartd warnings and ZFS events.
use crate::monitoring;
use anyhow::{Context, Result};
use regex::Regex;
use std::{env, path::Path, sync::LazyLock};

fn var(name: &str) -> Result<String> {
    env::var(name).with_context(|| format!("missing {name}"))
}

/// `disks` holds `NAME=DEVICE` pairs.
pub fn smart(key_file: &Path, recipient: &str, disks: &[String]) -> Result<()> {
    let device = var("SMARTD_DEVICE")?;
    let id = device.rsplit('/').next().unwrap_or(&device);
    let name = disks
        .iter()
        .filter_map(|disk| disk.split_once('='))
        .find_map(|(name, path)| (path == device).then_some(name))
        .unwrap_or(id);
    monitoring::mail(
        key_file,
        recipient,
        &format!("Predator: warning from disk {name}"),
        &format!("{}\n\nDisk: {id}", smart_text(&var("SMARTD_MESSAGE")?)),
    )
}

/// Drops smartd's device prefix and explains the raw counters it watches.
fn smart_text(message: &str) -> String {
    static CHANGE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"Attribute: (\d+) (\S+) changed from \d+ \[Raw (\d+)[^\]]*\] to \d+ \[Raw (\d+)",
        )
        .unwrap()
    });
    static DEVICE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^Device: [^,]*, ").unwrap());
    if let Some(change) = CHANGE.captures(message) {
        let counter = match &change[1] {
            "5" => "Bad blocks replaced",
            "187" => "Errors the disk could not correct",
            "198" => "Sectors that cannot be read",
            "199" => "Cable or connection errors",
            _ => &change[2],
        };
        return format!("{counter}: {}, up from {}", &change[4], &change[3]);
    }
    DEVICE.replace(message, "").into_owned()
}

pub fn zed(key_file: &Path, recipient: &str, subject: &str) -> Result<()> {
    let disk = env::var("ZEVENT_VDEV_PATH").ok();
    let text = zed_text(
        &var("ZEVENT_SUBCLASS")?,
        &var("ZEVENT_POOL")?,
        disk.as_deref(),
        env::var("ZEVENT_VDEV_STATE_STR").ok().as_deref(),
        &std::io::read_to_string(std::io::stdin())?,
    );
    monitoring::mail(key_file, recipient, subject, &text)
}

fn zed_text(
    event: &str,
    pool: &str,
    disk: Option<&str>,
    state: Option<&str>,
    report: &str,
) -> String {
    let disk = disk.map_or_else(
        || format!("Pool {pool}"),
        |disk| {
            let name = disk.rsplit('/').next().unwrap_or(disk);
            format!("Disk {name} in pool {pool}")
        },
    );
    match (event, state) {
        ("statechange", Some(state)) => format!("{disk} is now {state}."),
        ("scrub_finish" | "resilver_finish", _) => {
            // The report ends with `zpool status`; these lines give the result.
            let result: Vec<_> = report
                .lines()
                .map(str::trim)
                .filter(|line| line.starts_with("scan: ") || line.starts_with("errors: "))
                .collect();
            format!("Pool {pool}:\n{}", result.join("\n"))
        }
        ("io", _) => format!("{disk} had a read or write error."),
        ("checksum", _) => format!("{disk} returned corrupted data."),
        ("data", _) => format!("{disk} has data that ZFS could not repair."),
        _ => format!("{disk} reported {event}."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smart_warnings_say_what_changed() {
        let device = "Device: /dev/disk/by-id/ata-DISK [SAT], ";
        for (message, expected) in [
            (
                "SMART Usage Attribute: 187 Reported_Uncorrect changed from 100 [Raw 807] to 100 [Raw 808]",
                "Errors the disk could not correct: 808, up from 807",
            ),
            (
                "Temperature 80 Celsius reached critical limit of 80 Celsius (Min/Max 40/80!)",
                "Temperature 80 Celsius reached critical limit of 80 Celsius (Min/Max 40/80!)",
            ),
        ] {
            assert_eq!(smart_text(&format!("{device}{message}")), expected);
        }
    }

    #[test]
    fn zfs_events_name_the_disk_or_the_result() {
        let disk = Some("/dev/mapper/crypt-tank1");
        assert_eq!(
            zed_text("statechange", "tank", disk, Some("FAULTED"), ""),
            "Disk crypt-tank1 in pool tank is now FAULTED."
        );
        assert_eq!(
            zed_text("data", "tank", None, None, ""),
            "Pool tank has data that ZFS could not repair."
        );
        assert_eq!(
            zed_text(
                "scrub_finish",
                "tank",
                None,
                None,
                "ZFS has finished a scrub:\n\n  pool: tank\n state: ONLINE\n  \
                 scan: scrub repaired 0B in 01:00:00 with 3 errors\nconfig:\n\n\
                 errors: 3 data errors, use '-v' for a list\n"
            ),
            "Pool tank:\nscan: scrub repaired 0B in 01:00:00 with 3 errors\n\
             errors: 3 data errors, use '-v' for a list"
        );
    }
}
