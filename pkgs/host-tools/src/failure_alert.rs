//! Emails why a unit failed. The log stays in the journal.
use crate::{monitoring, util};
use anyhow::{Context, Result};
use regex::Regex;
use std::{env, path::Path, sync::LazyLock};

/// Longest reason worth reading in an email.
const MAX_REASON: usize = 300;

/// Runs from `OnFailure=`, where systemd describes the failed run in `MONITOR_*`.
pub fn run(key_file: &Path, recipient: &str, unit: &str) -> Result<()> {
    let monitor = |name| env::var(name).with_context(|| format!("systemd did not set {name}"));
    // Matches the unit's own output, without systemd's messages about it.
    let invocation = format!(
        "_SYSTEMD_INVOCATION_ID={}",
        monitor("MONITOR_INVOCATION_ID")?
    );
    let log = util::output(
        "journalctl",
        &["--no-pager", "--output=cat", "--lines=50", &invocation],
    )?;
    let name = unit.trim_end_matches(".service");
    monitoring::mail(
        key_file,
        recipient,
        &format!("Predator: {name} failed"),
        &format!(
            "{}\n\nFull log: journalctl -u {name} on Predator",
            reason(&monitor("MONITOR_SERVICE_RESULT")?, &log)
        ),
    )
}

fn reason(result: &str, log: &str) -> String {
    static STATUS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"exited (?:exit status|signal): \d+").unwrap());
    static STORE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"/nix/store/[a-z0-9]{32}-").unwrap());
    match result {
        "timeout" | "watchdog" => return "It took too long and was stopped.".into(),
        "oom-kill" => return "It ran out of memory.".into(),
        _ => {}
    }
    let lines: Vec<_> = log.lines().filter(|line| !line.trim().is_empty()).collect();
    let Some(last) = lines.len().checked_sub(1) else {
        return format!("It gave no reason (systemd result: {result}).");
    };
    // host-tools ends with its error, which can span lines.
    let start = lines
        .iter()
        .rposition(|line| line.starts_with("host-tools: "))
        .unwrap_or(last);
    // A command's exit status says nothing; its own last line does.
    let text = if start > 0 && STATUS.is_match(lines[start]) {
        lines[start - 1].to_owned()
    } else {
        lines[start..].join("\n")
    };
    let text = STORE.replace_all(text.trim_start_matches("host-tools: "), "");
    match text.char_indices().nth(MAX_REASON) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.into_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gives_the_error_instead_of_the_log() {
        for (result, log, expected) in [
            (
                "exit-code",
                "checking\nhost-tools: login issues:\nClaude: missing login\n",
                "login issues:\nClaude: missing login",
            ),
            (
                "exit-code",
                "Error: no container named ente_postgres\n\
                 host-tools: backup command /nix/store/0123456789abcdefghijklmnopqrstuv-podman/bin/podman exited exit status: 125\n",
                "Error: no container named ente_postgres",
            ),
            (
                "exit-code",
                "curl: (7) Failed to connect to 127.0.0.1 port 8317\n",
                "curl: (7) Failed to connect to 127.0.0.1 port 8317",
            ),
            ("timeout", "working\n", "It took too long and was stopped."),
            ("signal", "", "It gave no reason (systemd result: signal)."),
        ] {
            assert_eq!(reason(result, log), expected);
        }
        assert_eq!(
            reason("exit-code", &"é".repeat(400)).chars().count(),
            MAX_REASON + 1
        );
    }
}
