//! Cargo build directories go once their workspace sits idle for three days,
//! even when an unsettled thread or unsaved work keeps the workspace itself. A
//! build recreates them, and across many agent worktrees they hold most of the
//! disk.
//!
//! A workspace qualifies once no file, Git HEAD, T3 thread or OpenCode session
//! changed within the idle time and no T3 thread runs or waits there. A
//! directory is a build directory when Cargo's `.rustc_info.json` is at its
//! root. A build directory that Cargo locks or another process uses stays.
//!
//! A workspace that stays busy or held for weeks would never qualify, so there
//! each build directory goes on its own once nothing used it for three days.

use super::{Keeps, Row, Sources, What, When, human_size, relative};
use crate::{salvage, tree_scan, worktree_prune};
use anyhow::{Context, Result};
use std::{
    collections::BTreeSet,
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

/// How long a workspace stays idle before its build directories go, or a build
/// directory stays unused before it goes from a busy or held workspace.
/// `relatime` can record a read up to a day late, so this leaves at least two
/// days since the last Cargo run.
pub(super) const IDLE: Duration = Duration::from_secs(3 * 86_400);
/// Cargo writes this at the root of every build directory, and reads it on
/// every run.
const MARKER: &str = ".rustc_info.json";
/// Folders that hold no build directory worth finding.
const SKIP: &[&str] = &[".git", "node_modules"];
/// Cargo writes one of these at the root of each crate it unpacks or vendors.
/// Some crates ship rustdoc output with [`MARKER`] in it, dated years ago.
const CRATE_SOURCE: &[&str] = &[".cargo-ok", ".cargo-checksum.json"];

/// Why a workspace keeps its build directories, and since when it has been
/// busy when only its own activity keeps them.
#[derive(Clone)]
struct Busy {
    reason: String,
    since: Option<SystemTime>,
}

impl From<anyhow::Error> for Busy {
    fn from(error: anyhow::Error) -> Self {
        Self {
            reason: format!("{error:#}"),
            since: None,
        }
    }
}

/// A build directory to delete.
struct Build {
    path: PathBuf,
    device: u64,
    size: u64,
}

/// A workspace's build directories, and whether each can go now.
struct Assessed {
    builds: Vec<(PathBuf, Result<(), Busy>)>,
    device: u64,
}

/// The hourly run, under the cleanup lock, after workspace cleanup.
pub(super) fn auto(sources: &Sources, keeps: &Keeps) -> Result<()> {
    let now = SystemTime::now();
    let cutoff = now.checked_sub(IDLE).context("invalid idle time")?;
    remove(&due(sources, keeps, cutoff, now, None)?, None)
}

/// `sweep clean`: delete the build directories `chosen` that are idle since
/// `cutoff` now that the user confirmed them.
pub(super) fn clean(
    home: &Path,
    keeps: &Keeps,
    cutoff: SystemTime,
    chosen: &BTreeSet<PathBuf>,
    t3_offline: bool,
) -> Result<()> {
    let mut sources = Sources::list(home, t3_offline);
    sources.join_t3();
    let builds = due(&sources, keeps, cutoff, SystemTime::now(), Some(chosen))?;
    remove(&builds, Some(home))
}

/// The build directories idle since `cutoff`, out of `chosen` when given.
fn due(
    sources: &Sources,
    keeps: &Keeps,
    cutoff: SystemTime,
    now: SystemTime,
    chosen: Option<&BTreeSet<PathBuf>>,
) -> Result<Vec<Build>> {
    let processes = worktree_prune::process_paths()?;
    let mut builds = Vec::new();
    for assessed in assess(sources, keeps, cutoff, now, &processes, false) {
        for (path, verdict) in assessed.builds {
            if verdict.is_err() || chosen.is_some_and(|chosen| !chosen.contains(&path)) {
                continue;
            }
            let size = tree_scan::scan(&path, assessed.device, None, None, true)
                .with_context(|| format!("measure {}", path.display()))?
                .size
                .unwrap_or_default();
            builds.push(Build {
                path,
                device: assessed.device,
                size,
            });
        }
    }
    Ok(builds)
}

/// Rows for `sweep status` and the `sweep clean` preview: build directories
/// due now with their size, the rest with when they come due or why they
/// stay. Workspaces in `going` go whole, so their builds are not listed.
pub(super) fn rows(
    sources: &Sources,
    keeps: &Keeps,
    idle: Option<Duration>,
    now: SystemTime,
    going: &BTreeSet<&Path>,
) -> Result<Vec<Row>> {
    let idle = idle.unwrap_or(IDLE);
    let cutoff = now.checked_sub(idle).context("invalid idle time")?;
    let processes = worktree_prune::process_paths()?;
    let mut rows = Vec::new();
    for assessed in assess(sources, keeps, cutoff, now, &processes, true) {
        for (path, verdict) in assessed.builds {
            if going.iter().any(|workspace| path.starts_with(workspace)) {
                continue;
            }
            let (when, eligible_at, size) = match &verdict {
                Ok(()) => match in_use(&processes, &path) {
                    Some(reason) => (When::Waiting(reason), None, None),
                    None => {
                        let size = tree_scan::scan(&path, assessed.device, None, None, true)
                            .ok()
                            .and_then(|scan| scan.size);
                        (When::Now, None, size)
                    }
                },
                Err(Busy {
                    since: Some(since), ..
                }) => (When::Later { blocker: None }, Some(*since + idle), None),
                Err(Busy { reason, .. }) => (When::Waiting(reason.clone()), None, None),
            };
            rows.push(Row {
                what: What::Build,
                path,
                device: assessed.device,
                identity: None,
                when,
                size,
                eligible_at,
                file_activity: None,
                settled: false,
                branch: None,
                plan: None,
            });
        }
    }
    Ok(rows)
}

/// Each workspace with build directories, checked in parallel. `exact`
/// finds the newest activity for an estimate instead of stopping at the
/// first change since `cutoff`. `--within` moves `cutoff` forward, but never
/// shortens [`IDLE`] for a build directory judged on its own.
fn assess(
    sources: &Sources,
    keeps: &Keeps,
    cutoff: SystemTime,
    now: SystemTime,
    processes: &[tree_scan::ProcessPath],
    exact: bool,
) -> Vec<Assessed> {
    let held = keeps.holds(&sources.candidates, now);
    let unused_cutoff = cutoff.min(now - IDLE);
    let workspaces: BTreeSet<_> = sources
        .candidates
        .iter()
        .map(|candidate| candidate.path.as_path())
        .collect();
    tree_scan::parallel(&sources.candidates, |candidate| {
        let builds = directories(&candidate.path, candidate.device, &workspaces);
        let verdict = if builds.is_empty() {
            Ok(())
        } else if let Some(reason) = held(&candidate.path) {
            Err(Busy {
                reason,
                since: None,
            })
        } else {
            idle(sources, candidate, cutoff, exact).and_then(|()| {
                match builds.iter().find_map(|path| user(processes, path)) {
                    Some(reason) => Err(Busy {
                        reason,
                        since: None,
                    }),
                    None => Ok(()),
                }
            })
        };
        let builds = builds
            .into_iter()
            .map(|path| {
                let alone = verdict.is_err()
                    && !keeps.holds_inside(&path, now)
                    && !workspaces.iter().any(|nested| nested.starts_with(&path))
                    && unused_since(&path, unused_cutoff);
                let verdict = if alone { Ok(()) } else { verdict.clone() };
                (path, verdict)
            })
            .collect();
        Assessed {
            builds,
            device: candidate.device,
        }
    })
    .into_iter()
    .filter(|assessed| !assessed.builds.is_empty())
    .collect()
}

/// Whether nothing used the workspace since `cutoff`.
fn idle(
    sources: &Sources,
    candidate: &worktree_prune::Candidate,
    cutoff: SystemTime,
    exact: bool,
) -> Result<(), Busy> {
    let path = &candidate.path;
    sources.check_sessions(path, cutoff)?;
    sources.check_owner(candidate, cutoff, false)?;
    let linked = candidate.kind.linked();
    let git = linked
        .then(|| worktree_prune::git_activity(path))
        .flatten()
        .filter(|(time, _)| *time >= cutoff);
    let own_git = linked.then(|| path.join(".git"));
    let scan = if exact {
        tree_scan::complete(path, candidate.device, own_git.as_deref(), false)?
    } else {
        std::sync::Arc::new(tree_scan::scan(
            path,
            candidate.device,
            own_git.as_deref(),
            Some(cutoff),
            false,
        )?)
    };
    let files = (scan.newest >= cutoff).then(|| (scan.newest, scan.newest_path.clone()));
    let latest = [git, files]
        .into_iter()
        .flatten()
        .max_by_key(|(time, _)| *time);
    match latest {
        Some((time, changed)) => Err(Busy {
            reason: format!("{} changed within the idle time", changed.display()),
            since: Some(time),
        }),
        None => Ok(()),
    }
}

/// Whether nothing wrote to `build` and no Cargo run read it since `cutoff`.
/// Anything unreadable counts as used.
fn unused_since(build: &Path, cutoff: SystemTime) -> bool {
    let unused = || -> std::io::Result<bool> {
        if build.symlink_metadata()?.modified()? >= cutoff {
            return Ok(false);
        }
        let mut pending = vec![build.to_owned()];
        while let Some(dir) = pending.pop() {
            for entry in fs::read_dir(&dir)? {
                let entry = entry?;
                let info = entry.metadata()?;
                // Build directories nest, each with its own marker.
                if info.modified()? >= cutoff
                    || (entry.file_name() == MARKER && info.accessed()? >= cutoff)
                {
                    return Ok(false);
                }
                if info.is_dir() {
                    pending.push(entry.path());
                }
            }
        }
        Ok(true)
    };
    unused().unwrap_or(false)
}

/// Build directories under `root` on its filesystem, outside the nested
/// `workspaces` that are checked on their own.
fn directories(root: &Path, device: u64, workspaces: &BTreeSet<&Path>) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![root.to_owned()];
    while let Some(dir) = pending.pop() {
        // A folder that vanished or that we cannot read holds nothing to delete.
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        if dir != root && dir.join(MARKER).is_file() {
            found.push(dir);
            continue;
        }
        if CRATE_SOURCE.iter().any(|name| dir.join(name).is_file()) {
            continue;
        }
        for entry in entries.flatten() {
            let path = entry.path();
            let skip = SKIP.iter().any(|name| entry.file_name() == **name)
                || workspaces.contains(path.as_path());
            if !skip
                && let Ok(info) = entry.metadata()
                && info.is_dir()
                && info.dev() == device
            {
                pending.push(path);
            }
        }
    }
    found.sort();
    found
}

/// Delete each build directory no Cargo build holds.
fn remove(builds: &[Build], home: Option<&Path>) -> Result<()> {
    let show = |path: &Path| match home {
        Some(home) => format!("~/{}", relative(path, home)),
        None => path.display().to_string(),
    };
    let mut failures = Vec::new();
    let mut freed = 0;
    for build in builds {
        let result = (|| -> Result<bool> {
            let Some(_locks) = cargo_locks(&build.path)? else {
                println!("Skipped {}: {CARGO_BUSY}.", show(&build.path));
                return Ok(false);
            };
            // Deleting the previous ones can take minutes.
            if let Some(user) = user(&worktree_prune::process_paths()?, &build.path) {
                println!("Skipped {}: {user}.", show(&build.path));
                return Ok(false);
            }
            let info = build.path.symlink_metadata()?;
            if !info.is_dir() || info.dev() != build.device {
                return Ok(false);
            }
            salvage::remove_dir_all_parallel(&build.path)
                .with_context(|| format!("delete {}", build.path.display()))?;
            Ok(true)
        })();
        match result {
            Ok(true) => {
                freed += build.size;
                println!(
                    "Deleted {} ({}).",
                    show(&build.path),
                    human_size(build.size)
                );
            }
            Ok(false) => {}
            Err(error) => failures.push(format!("{}: {error:#}", build.path.display())),
        }
    }
    if freed > 0 {
        println!("Freed {} of build directories.", human_size(freed));
    }
    anyhow::ensure!(failures.is_empty(), "{}", failures.join("\n"));
    Ok(())
}

const CARGO_BUSY: &str = "Cargo is using it";

/// Why `build` cannot go right now: a Cargo lock or another process.
fn in_use(processes: &[tree_scan::ProcessPath], build: &Path) -> Option<String> {
    match cargo_locks(build) {
        Ok(Some(_)) => user(processes, build),
        Ok(None) => Some(CARGO_BUSY.into()),
        Err(error) => Some(format!("cannot check Cargo's locks: {error:#}")),
    }
}

/// A process working in or holding a file under `build`.
fn user(processes: &[tree_scan::ProcessPath], build: &Path) -> Option<String> {
    let process = processes
        .iter()
        .find(|process| process.path.starts_with(build))?;
    Some(format!(
        "{} ({}) uses {}",
        process.name,
        process.pid,
        build.display()
    ))
}

/// Cargo's locks in a build directory, held, or `None` if a build holds one.
/// Each profile folder has them, up to `<target>/<triple>/<profile>`.
fn cargo_locks(build: &Path) -> Result<Option<Vec<fs::File>>> {
    use std::fs::TryLockError;
    let mut held = Vec::new();
    let mut pending = vec![(build.to_owned(), 0)];
    while let Some((dir, depth)) = pending.pop() {
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let name = entry.file_name();
            let kind = entry.file_type()?;
            if kind.is_dir() && depth < 2 {
                pending.push((entry.path(), depth + 1));
            } else if kind.is_file()
                && name
                    .to_str()
                    .is_some_and(|name| name.starts_with(".cargo-") && name.ends_with("lock"))
            {
                let file = fs::File::options()
                    .read(true)
                    .write(true)
                    .open(entry.path())?;
                match file.try_lock() {
                    Ok(()) => held.push(file),
                    Err(TryLockError::WouldBlock) => return Ok(None),
                    Err(TryLockError::Error(error)) => return Err(error.into()),
                }
            }
        }
    }
    Ok(Some(held))
}
