//! Plan a deploy (docs/deploy.md): which hosts need which steps, and what
//! blocks syncing them. Read-only: it probes each host over SSH and evaluates
//! the local working tree, but builds, pulls and applies nothing.

use anyhow::{Context, Result};
use std::{
    collections::BTreeMap,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
};

/// Prints `key=value` lines describing a host's checkout and active config.
const PROBE: &str = r#"
cd ~/dev/dotfiles 2>/dev/null || { echo error=no checkout at ~/dev/dotfiles; exit 0; }
echo head=$(git rev-parse HEAD)
echo dirty=$(git status --porcelain | wc -l)
echo ahead=$(git rev-list --count '@{u}..HEAD' 2>/dev/null || echo unknown)
if [ -e /etc/NIXOS ]; then
  echo kind=nixos
  echo active=$(readlink -f /run/current-system)
else
  echo kind=home
  echo active=$(readlink -f ~/.local/state/nix/profiles/home-manager 2>/dev/null)
fi
"#;

#[derive(Debug, Default, PartialEq)]
pub(crate) struct Probe {
    head: String,
    dirty: usize,
    ahead: Option<usize>,
    nixos: bool,
    active: String,
}

pub(crate) fn parse_probe(text: &str) -> Result<Probe> {
    let fields: BTreeMap<_, _> = text.lines().filter_map(|l| l.split_once('=')).collect();
    if let Some(error) = fields.get("error") {
        anyhow::bail!("{error}");
    }
    let field = |key| fields.get(key).copied().unwrap_or_default().trim();
    Ok(Probe {
        head: field("head").into(),
        dirty: field("dirty")
            .parse()
            .context("probe reported no dirty count")?,
        ahead: field("ahead").parse().ok(),
        nixos: field("kind") == "nixos",
        active: field("active").into(),
    })
}

/// What the plan says about one host.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Plan {
    pub blockers: Vec<String>,
    pub steps: Vec<String>,
    pub notes: Vec<String>,
}

pub(crate) struct Facts<'a> {
    pub host: &'a str,
    pub local: bool,
    pub probe: &'a Probe,
    /// Whether the local HEAD contains the host's HEAD, so `pull --ff-only` works.
    pub fast_forward: bool,
    pub desired: &'a Result<String>,
    /// Files that differ between the host's HEAD and the local working tree.
    pub changed: &'a [String],
    pub host_rules: bool,
}

pub(crate) fn plan(facts: &Facts) -> Plan {
    let Facts {
        host,
        probe,
        changed,
        ..
    } = *facts;
    let mut plan = Plan::default();
    if probe.dirty > 0 {
        if facts.local {
            plan.notes
                .push(format!("{} uncommitted paths to commit first", probe.dirty));
        } else {
            plan.blockers
                .push(format!("{} uncommitted paths in its checkout", probe.dirty));
        }
    }
    match probe.ahead {
        Some(0) => {}
        Some(n) if facts.local => plan.notes.push(format!("{n} commits to push")),
        Some(n) => plan.blockers.push(format!("{n} unpushed commits")),
        None => plan
            .blockers
            .push("no upstream branch to compare with".into()),
    }
    if !facts.local && !facts.fast_forward {
        plan.blockers
            .push("its HEAD is not in the local history; pull would not fast-forward".into());
    }
    let (target, apply) = if probe.nixos {
        (
            "system",
            "build the toplevel on main or laptop and nix copy it, back up Hermes if its revision changes, then predator-boot switch",
        )
    } else {
        (
            "Home Manager",
            "build activationPackage and run its activate",
        )
    };
    match facts.desired {
        Ok(out) if *out == probe.active => {}
        Ok(out) => plan.steps.push(format!(
            "{target}: {apply}\n      {} -> {out}",
            probe.active
        )),
        Err(error) => plan
            .blockers
            .push(format!("{target} evaluation failed: {error:#}")),
    }
    let touches = |prefix: &str| changed.iter().any(|path| path.starts_with(prefix));
    if touches("dotfiles/") {
        plan.steps
            .push("chezmoi: dotfiles/ changed; apply where `chezmoi diff` shows changes".into());
    }
    if !probe.nixos && touches("arch/maintenance/") {
        plan.steps
            .push("Arch maintenance: sudo \"$(command -v host-tools)\" arch-maintenance".into());
    }
    if touches(&format!("arch/{host}-boot.nix")) {
        plan.steps
            .push("UKI: boot-sensitive, ask before rebuilding it".into());
    }
    if facts.host_rules && touches(&format!("hosts/{host}/")) {
        plan.notes
            .push(format!("read hosts/{host}/AGENTS.md before applying"));
    }
    plan
}

/// Every host has a home: NixOS hosts import theirs, Arch hosts build it standalone.
fn hosts(flake: &Path) -> Result<Vec<String>> {
    let mut hosts = Vec::new();
    for entry in std::fs::read_dir(flake.join("hosts")).context("read hosts/")? {
        let entry = entry?;
        if entry.path().join("home.nix").is_file() {
            hosts.push(entry.file_name().to_string_lossy().into_owned());
        }
    }
    hosts.sort();
    Ok(hosts)
}

fn probe(host: &str, local: bool) -> Result<Probe> {
    let mut command = if local {
        Command::new("bash")
    } else {
        // Feeding the script to `bash -s` keeps it out of the remote login
        // shell's quoting (predator's is nu).
        let mut ssh = Command::new("ssh");
        ssh.args([
            "-o",
            "BatchMode=yes",
            "-o",
            "ConnectTimeout=5",
            host,
            "bash",
        ]);
        ssh
    };
    let mut child = command
        .arg("-s")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("start probe for {host}"))?;
    child
        .stdin
        .take()
        .context("probe stdin")?
        .write_all(PROBE.as_bytes())?;
    let output = child.wait_with_output()?;
    anyhow::ensure!(
        output.status.success(),
        "unreachable ({}): {}",
        output.status,
        String::from_utf8_lossy(&output.stderr).trim()
    );
    parse_probe(&String::from_utf8_lossy(&output.stdout))
}

fn desired(flake: &Path, host: &str, nixos: bool) -> Result<String> {
    let attr = if nixos {
        format!("nixosConfigurations.{host}.config.system.build.toplevel.outPath")
    } else {
        format!("homeConfigurations.{host}.activationPackage.outPath")
    };
    let output = Command::new("nix")
        .args(["eval", "--raw", "--no-update-lock-file"])
        .arg(format!("{}#{attr}", flake.display()))
        .stderr(Stdio::piped())
        .output()
        .context("start nix eval")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let error = stderr
            .lines()
            .find(|l| l.trim_start().starts_with("error"))
            .unwrap_or("nix eval failed");
        anyhow::bail!("{}", error.trim());
    }
    Ok(String::from_utf8(output.stdout)?.trim().into())
}

fn git(flake: &Path, args: &[&str]) -> Result<String> {
    crate::util::output("git", &[&["-C", crate::util::path(flake)?], args].concat())
}

/// Paths that differ between `base` and the local working tree, untracked files included.
fn changed(flake: &Path, base: &str) -> Result<Vec<String>> {
    let mut paths: Vec<String> = git(flake, &["diff", "--name-only", base])?
        .lines()
        .chain(git(flake, &["ls-files", "--others", "--exclude-standard"])?.lines())
        .map(Into::into)
        .collect();
    paths.sort();
    paths.dedup();
    Ok(paths)
}

pub fn run(flake: &Path) -> Result<()> {
    let flake = flake
        .canonicalize()
        .with_context(|| format!("open {}", flake.display()))?;
    let this = crate::monitoring::hostname()?;
    let hosts = hosts(&flake)?;
    let untracked = git(&flake, &["ls-files", "--others", "--exclude-standard"])?;
    let reports: Vec<_> = thread::scope(|scope| {
        let handles: Vec<_> = hosts
            .iter()
            .map(|host| {
                let flake = &flake;
                let local = *host == this;
                scope.spawn(move || {
                    let probe = probe(host, local)?;
                    let desired = desired(flake, host, probe.nixos);
                    Ok::<_, anyhow::Error>((probe, desired))
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().expect("probe thread panicked"))
            .collect()
    });

    println!(
        "Deploy plan for {} (evaluated from this working tree)",
        flake.display()
    );
    if !untracked.trim().is_empty() {
        println!(
            "Untracked files are not evaluated by Nix until added:\n  {}",
            untracked.trim().replace('\n', "\n  ")
        );
    }
    for (host, report) in hosts.iter().zip(reports) {
        let local = *host == this;
        let label = if local {
            format!("{host} (this host)")
        } else {
            host.clone()
        };
        let (probe, desired) = match report {
            Ok(report) => report,
            Err(error) => {
                println!("\n{label}: BLOCKED\n  - {error:#}");
                continue;
            }
        };
        let fast_forward = local
            || git(
                &flake,
                &["merge-base", "--is-ancestor", &probe.head, "HEAD"],
            )
            .is_ok();
        // This host's checkout already holds the work, so compare it with
        // what was last pushed, as docs/deploy.md does with `old`.
        let base = if local { "@{u}" } else { probe.head.as_str() };
        let changed = if fast_forward {
            changed(&flake, base)?
        } else {
            Vec::new()
        };
        let plan = plan(&Facts {
            host,
            local,
            probe: &probe,
            fast_forward,
            desired: &desired,
            changed: &changed,
            host_rules: flake.join("hosts").join(host).join("AGENTS.md").is_file(),
        });
        let status = if !plan.blockers.is_empty() {
            "BLOCKED"
        } else if plan.steps.is_empty() {
            "skip, nothing to apply"
        } else {
            "apply"
        };
        let kind = if probe.nixos { "NixOS" } else { "Home Manager" };
        println!("\n{label} [{kind}]: {status}");
        for (mark, lines) in [
            ("!", &plan.blockers),
            ("-", &plan.steps),
            ("note:", &plan.notes),
        ] {
            for line in lines {
                println!("  {mark} {line}");
            }
        }
    }
    Ok(())
}

pub fn default_flake() -> PathBuf {
    std::env::var_os("HOME").map_or_else(
        || PathBuf::from("."),
        |home| Path::new(&home).join("dev/dotfiles"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn probe(nixos: bool) -> Probe {
        Probe {
            head: "abc".into(),
            dirty: 0,
            ahead: Some(0),
            nixos,
            active: "/nix/store/old".into(),
        }
    }

    fn facts<'a>(
        host: &'a str,
        probe: &'a Probe,
        desired: &'a Result<String>,
        changed: &'a [String],
    ) -> Facts<'a> {
        Facts {
            host,
            local: false,
            probe,
            fast_forward: true,
            desired,
            changed,
            host_rules: true,
        }
    }

    #[test]
    fn parses_probe_output() -> Result<()> {
        let text = "head=abc\ndirty=2\nahead=unknown\nkind=nixos\nactive=/nix/store/x\n";
        let probe = parse_probe(text)?;
        assert_eq!(
            probe,
            Probe {
                head: "abc".into(),
                dirty: 2,
                ahead: None,
                nixos: true,
                active: "/nix/store/x".into()
            }
        );
        assert!(parse_probe("error=no checkout\n").is_err());
        Ok(())
    }

    #[test]
    fn unchanged_host_is_skipped() {
        let probe = probe(false);
        let desired = Ok("/nix/store/old".into());
        assert_eq!(
            plan(&facts(
                "main",
                &probe,
                &desired,
                &["hosts/predator/x.nix".into()]
            )),
            Plan::default()
        );
    }

    #[test]
    fn changed_paths_select_steps_for_matching_hosts() {
        let changed = [
            "dotfiles/x".into(),
            "arch/maintenance/a.py".into(),
            "arch/laptop-boot.nix".into(),
            "hosts/laptop/home.nix".into(),
        ];
        let desired = Ok("/nix/store/new".into());
        let home = probe(false);
        let laptop = plan(&facts("laptop", &home, &desired, &changed));
        assert_eq!(laptop.steps.len(), 4, "{laptop:?}");
        assert!(laptop.steps[0].starts_with("Home Manager"));
        assert_eq!(
            laptop.notes,
            ["read hosts/laptop/AGENTS.md before applying"]
        );

        let nixos = probe(true);
        let predator = plan(&facts("predator", &nixos, &desired, &changed));
        assert_eq!(predator.steps.len(), 2, "{predator:?}");
        assert!(predator.steps[0].starts_with("system"));
        assert!(predator.notes.is_empty());
    }

    #[test]
    fn remote_work_blocks_but_local_edits_do_not() {
        let mut dirty = probe(false);
        dirty.dirty = 3;
        dirty.ahead = Some(1);
        let desired = Ok("/nix/store/old".into());
        let mut remote = facts("main", &dirty, &desired, &[]);
        remote.fast_forward = false;
        assert_eq!(plan(&remote).blockers.len(), 3);

        let mut local = facts("main", &dirty, &desired, &[]);
        local.local = true;
        let local = plan(&local);
        assert!(local.blockers.is_empty(), "{local:?}");
        assert_eq!(
            local.notes,
            ["3 uncommitted paths to commit first", "1 commits to push"]
        );
    }
}
