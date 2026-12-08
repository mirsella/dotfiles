//! `sweep builds`: delete Cargo build directories in workspaces idle for 12
//! hours, long before the workspace itself goes. A build recreates them, and
//! across many agent worktrees they hold most of the disk.
//!
//! A workspace qualifies once no file, Git HEAD, T3 thread or OpenCode session
//! changed within the idle time and no T3 thread runs or waits there. A
//! directory is a build directory when Cargo's `.rustc_info.json` is at its
//! root. One a Cargo build locks or another process uses stays.

use super::{Keeps, Prune, Sources, confirm, human_size, lock, parse_age, relative, state_dir};
use crate::{salvage, tree_scan, worktree_prune};
use anyhow::{Context, Result};
use std::{
    collections::BTreeSet,
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

/// How long a workspace stays idle before its build directories go.
const IDLE: Duration = Duration::from_secs(12 * 3600);
/// Cargo writes this at the root of every build directory.
const MARKER: &str = ".rustc_info.json";
/// Folders that hold no build directory worth finding.
const SKIP: &[&str] = &[".git", "node_modules"];

/// Workspaces that keep their build directories, and why.
type Kept = Vec<(PathBuf, String)>;

/// A build directory to delete.
struct Build {
    path: PathBuf,
    device: u64,
    size: u64,
}

/// The hourly run, under the cleanup lock, after workspace cleanup.
pub(super) fn auto(sources: &Sources, keeps: &Keeps) -> Result<()> {
    let now = SystemTime::now();
    let held = keeps.holds(&sources.candidates, now);
    let cutoff = now.checked_sub(IDLE).context("invalid idle time")?;
    let (builds, _) = find(sources, cutoff, &held)?;
    remove(&builds, None)
}

/// `sweep builds`: preview, confirm and delete.
pub(super) fn run(home: &Path, age: Option<&str>, mode: Prune, t3_offline: bool) -> Result<()> {
    let dir = state_dir(home);
    let _lock = lock(&dir)?;
    let now = SystemTime::now();
    let cutoff = match age {
        Some(age) => parse_age(age, now)?,
        None => now.checked_sub(IDLE).context("invalid idle time")?,
    };
    let keeps = Keeps::load(&dir)?;
    let mut sources = Sources::list(home, t3_offline);
    sources.join_t3();
    for failure in &sources.failures {
        eprintln!("Could not list {failure}");
    }
    let held = keeps.holds(&sources.candidates, now);
    let (builds, kept) = find(&sources, cutoff, &held)?;
    for (path, reason) in &kept {
        println!("Keeping ~/{}: {reason}", relative(path, home));
    }
    if builds.is_empty() {
        println!("No idle build directories.");
        return Ok(());
    }
    for build in &builds {
        println!(
            "~/{} ({})",
            relative(&build.path, home),
            human_size(build.size)
        );
    }
    let total = builds.iter().map(|build| build.size).sum();
    println!(
        "{} build directories, {} in file blocks.",
        builds.len(),
        human_size(total)
    );
    if mode.dry_run || (!mode.yes && !confirm("Delete these build directories?")?) {
        return Ok(());
    }
    remove(&builds, Some(home))
}

/// The build directories of every idle workspace, with the workspaces
/// that keep theirs and why.
fn find(
    sources: &Sources,
    cutoff: SystemTime,
    held: &(dyn Fn(&Path) -> Option<String> + Sync),
) -> Result<(Vec<Build>, Kept)> {
    let workspaces: BTreeSet<_> = sources
        .candidates
        .iter()
        .map(|candidate| candidate.path.as_path())
        .collect();
    let processes = worktree_prune::process_paths()?;
    let results = tree_scan::parallel(&sources.candidates, |candidate| {
        let builds = directories(&candidate.path, candidate.device, &workspaces);
        if builds.is_empty() {
            return Ok(Vec::new());
        }
        if let Some(reason) = held(&candidate.path) {
            return Err(reason);
        }
        idle(sources, candidate, cutoff).map_err(|error| format!("{error:#}"))?;
        let mut found = Vec::new();
        for path in builds {
            if let Some(user) = user(&processes, &path) {
                return Err(user);
            }
            let size = tree_scan::scan(&path, candidate.device, None, None, true)
                .map_err(|error| format!("measure {}: {error:#}", path.display()))?
                .size
                .unwrap_or_default();
            found.push(Build {
                path,
                device: candidate.device,
                size,
            });
        }
        Ok(found)
    });
    let (mut builds, mut kept) = (Vec::new(), Vec::new());
    for (candidate, result) in sources.candidates.iter().zip(results) {
        match result {
            Ok(found) => builds.extend(found),
            Err(reason) => kept.push((candidate.path.clone(), reason)),
        }
    }
    Ok((builds, kept))
}

/// Whether nothing used the workspace since `cutoff`.
fn idle(
    sources: &Sources,
    candidate: &worktree_prune::Candidate,
    cutoff: SystemTime,
) -> Result<()> {
    let path = &candidate.path;
    sources.check_sessions(path, cutoff)?;
    sources.check_owner(candidate, cutoff, false)?;
    let linked = candidate.kind.linked();
    if linked
        && let Some((time, changed)) = worktree_prune::git_activity(path)
        && time >= cutoff
    {
        anyhow::bail!("Git changed {} within the idle time", changed.display());
    }
    let own_git = linked.then(|| path.join(".git"));
    let scan = tree_scan::scan(
        path,
        candidate.device,
        own_git.as_deref(),
        Some(cutoff),
        false,
    )?;
    if scan.newest >= cutoff {
        anyhow::bail!(
            "{} changed within the idle time",
            scan.newest_path.display()
        );
    }
    Ok(())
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

/// Delete each build directory no Cargo build holds, keeping the time of
/// the folder that held it: a deleted cache is not activity.
fn remove(builds: &[Build], home: Option<&Path>) -> Result<()> {
    let show = |path: &Path| match home {
        Some(home) => format!("~/{}", relative(path, home)),
        None => path.display().to_string(),
    };
    let processes = worktree_prune::process_paths()?;
    let mut failures = Vec::new();
    let mut freed = 0;
    for build in builds {
        let result = (|| -> Result<bool> {
            let Some(_locks) = cargo_locks(&build.path)? else {
                println!("Skipped {}: a Cargo build holds it.", show(&build.path));
                return Ok(false);
            };
            if let Some(user) = user(&processes, &build.path) {
                println!("Skipped {}: {user}.", show(&build.path));
                return Ok(false);
            }
            let info = build.path.symlink_metadata()?;
            if !info.is_dir() || info.dev() != build.device {
                return Ok(false);
            }
            let parent = build.path.parent().context("no parent")?;
            let time = parent.symlink_metadata()?.modified()?;
            salvage::remove_dir_all_parallel(&build.path)
                .with_context(|| format!("delete {}", build.path.display()))?;
            fs::File::open(parent)?.set_modified(time)?;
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
