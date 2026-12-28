//! Whether T3 Code counts each workstation as always on. T3 has no setting for
//! it: the server records its uptime in five-minute slots and answers once two
//! of the last three days agree, always on meaning 22 hours up in a day. It
//! reads the record again for each answer, so deleting it needs no restart.

use crate::{monitoring, util};
use anyhow::{Result, ensure};
use std::thread;

/// Hosts that run a T3 server. Predator's ~/.t3 marker keeps T3 off it.
const HOSTS: [&str; 2] = ["main", "laptop"];

const VERDICT: &str = r#"
set -euo pipefail
data=~/.t3/userdata
verdict() {
  { port=$(jq -er .port "$data/server-runtime.json") &&
    curl -fsS -m 5 "http://127.0.0.1:$port/.well-known/t3/environment" |
    jq -er 'if .alwaysOn == null then "undecided" elif .alwaysOn then "always on" else "not always on" end'
  } 2>/dev/null || echo "unknown, T3 is not answering"
}
before=$(verdict)
"#;

const RESET: &str = r#"
record=$data/secrets/environment-uptime.bin
rm -f -- "$record"
# A save already under way can put the old record back.
sleep 1
after=$(verdict)
case $after in
  *"always on")
    echo "T3 still says $after after deleting $record; retry, then check whether T3 moved it" >&2
    exit 1 ;;
esac
echo "$before -> $after"
"#;

pub fn run(reset: bool) -> Result<()> {
    let this = &monitoring::hostname()?;
    let script = &[VERDICT, if reset { RESET } else { "echo \"$before\"" }].concat();
    let reports = thread::scope(|scope| {
        HOSTS
            .map(|host| scope.spawn(move || util::host_script(host, host == this, script)))
            .map(|handle| handle.join().expect("host thread panicked"))
    });
    let mut failed = Vec::new();
    for (host, report) in HOSTS.into_iter().zip(reports) {
        match report {
            Ok(verdict) => println!("{host}: {}", verdict.trim()),
            Err(error) => {
                println!("{host}: failed: {error:#}");
                failed.push(host);
            }
        }
    }
    ensure!(failed.is_empty(), "failed on {}", failed.join(", "));
    Ok(())
}
