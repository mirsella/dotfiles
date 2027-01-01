//! What an upgrade leaves for its user to do.

use std::{
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom},
    path::Path,
    process::Command,
};

use anyhow::{Context, Result, ensure};

pub const PACMAN_LOG: &str = "/var/log/pacman.log";

/// Where pacman's log ends now.
pub fn pacman_log_end() -> u64 {
    fs::metadata(PACMAN_LOG).map_or(0, |log| log.len())
}

/// The packages that pacman's last transaction has installed, looking only at
/// what it logged after `start`.
pub fn last_installed(start: u64) -> io::Result<Vec<String>> {
    let mut log = Vec::new();
    let mut file = File::open(PACMAN_LOG)?;
    file.seek(SeekFrom::Start(start))?;
    file.read_to_end(&mut log)?;
    Ok(last_transaction(&String::from_utf8_lossy(&log)))
}

fn last_transaction(log: &str) -> Vec<String> {
    let Some((_, transaction)) = log.rsplit_once("[ALPM] transaction started\n") else {
        return Vec::new();
    };
    let installed = |line: &str| {
        let (_, action) = line.split_once("] [ALPM] ")?;
        let mut words = action.split(' ');
        ["installed", "upgraded", "reinstalled", "downgraded"]
            .contains(&words.next()?)
            .then(|| words.next().map(Into::into))?
    };
    transaction.lines().filter_map(installed).collect()
}

/// Whether the running kernel lost its modules, so it can't load any more of
/// them. What DKMS leaves behind is outside this directory.
pub fn needs_reboot() -> bool {
    let system = rustix::system::uname();
    !Path::new("/usr/lib/modules")
        .join(&*system.release().to_string_lossy())
        .join("kernel")
        .exists()
}

/// New versions of config files that pacman kept beside the edited ones.
pub fn unmerged_configs() -> Result<Vec<String>> {
    let listed = match Command::new("pacdiff").arg("--output").output() {
        // From the optional pacman-contrib.
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        listed => listed.context("run pacdiff")?,
    };
    ensure!(
        listed.status.success(),
        "pacdiff failed: {}",
        String::from_utf8_lossy(&listed.stderr).trim()
    );
    let listed = String::from_utf8_lossy(&listed.stdout);
    Ok(listed.lines().map(Into::into).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_what_an_interrupted_transaction_installed() {
        let log = "\
[2027-01-01T16:14:50+0100] [ALPM] transaction started
[2027-01-01T16:14:51+0100] [ALPM] upgraded earlier (1-1 -> 2-1)
[2027-01-01T16:14:52+0100] [ALPM] transaction completed
[2027-01-01T16:20:46+0100] [ALPM] running '00-timeshift-autosnap.hook'...
[2027-01-01T16:20:48+0100] [ALPM] transaction started
[2027-01-01T16:20:49+0100] [ALPM] upgraded linux-cachyos (7.4.0-6 -> 7.4.1-1)
[2027-01-01T16:20:50+0100] [ALPM-SCRIPTLET] installed something else
[2027-01-01T16:20:51+0100] [ALPM] installed icu (79.1-1)
[2027-01-01T16:20:51+0100] [ALPM] removed old-icu (78.1-1)
[2027-01-01T16:20:51+0100] [ALPM] transaction interrupted
";
        assert_eq!(last_transaction(log), ["linux-cachyos", "icu"]);
        assert!(last_transaction("").is_empty());
    }
}
