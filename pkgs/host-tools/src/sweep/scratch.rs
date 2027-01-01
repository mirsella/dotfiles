//! What agents leave in the primary checkouts under ~/dev:
//!
//! - Folders in a checkout's root `.scratch/`, untouched for 30 days. They can
//!   hold backups or notes nobody saved elsewhere, so the timer never removes
//!   them. The listing sums them up per checkout, and only
//!   `sweep clean --only scratch` removes them, after the usual checks and saves.
//! - Nix build links (`nix build`'s `result`) at a checkout's root or anywhere
//!   in its `.scratch/`, seven days old. Each one keeps its whole closure out of
//!   reach of Nix's garbage collection, which uses the same seven days. The
//!   timer removes the link; the next collection frees the space.

use super::{Item, Keeps, Row, What, When, discover, listing::human_size};
use crate::{
    salvage, tree_scan,
    worktree_prune::{self, Candidate, Kind, decide_once, keep_unless},
};
use anyhow::{Context, Result, ensure};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

/// Days a `.scratch/` folder sits untouched before sweep offers to remove it.
pub(super) const IDLE: Duration = Duration::from_secs(30 * 86_400);
/// Days before a Nix build link goes, as long as Nix keeps old generations.
pub(super) const LINK_DAYS: u64 = 7;
/// Nix registers every build link here as a symlink to the link.
const NIX_ROOTS: &str = "/nix/var/nix/gcroots/auto";

/// The folders in each primary checkout's `.scratch/`, except workspaces
/// sweep already manages on their own, such as a worktree created there.
pub(super) fn candidates(home: &Path, managed: &[Candidate]) -> Result<Vec<Candidate>> {
    let managed: BTreeSet<_> = managed.iter().map(|entry| entry.path.as_path()).collect();
    let mut found = Vec::new();
    for checkout in worktree_prune::dev_checkouts(&home.join("dev"))? {
        let scratch = checkout.join(".scratch");
        // A symlinked .scratch belongs to whatever it points to.
        if scratch.symlink_metadata().is_ok_and(|info| info.is_dir()) {
            found.extend(worktree_prune::folder_candidates(
                Kind::TaskScratch,
                &scratch,
                1,
            )?);
        }
    }
    found.retain(|candidate| !managed.contains(candidate.path.as_path()));
    Ok(found)
}

/// The scratch folders, and everything that decides whether one can go.
struct Folders {
    candidates: Vec<Candidate>,
    /// The candidates and every managed workspace, for holds and nesting.
    all: Vec<Candidate>,
    sessions: Vec<(PathBuf, SystemTime)>,
}

impl Folders {
    fn list(home: &Path) -> Result<Self> {
        let (mut all, failures) = discover(home);
        // An unlisted worktree inside a folder would go with it unchecked.
        ensure!(failures.is_empty(), "{}", failures.join("\n"));
        let candidates = candidates(home, &all)?;
        all.extend(candidates.iter().cloned());
        let database = home.join(".local/share/opencode/opencode.db");
        Ok(Self {
            candidates,
            all,
            sessions: worktree_prune::session_activity(&database)?,
        })
    }

    fn check(
        &self,
        candidate: &Candidate,
        cutoff: SystemTime,
    ) -> Result<worktree_prune::Fingerprint> {
        let Candidate { path, device, .. } = candidate;
        worktree_prune::check_sessions(&self.sessions, path, cutoff)?;
        // The usual checks go by directory times. Those miss a file rewritten
        // in place, such as a VM image or a database, which is not saved here.
        let scan = tree_scan::complete(path, *device, None, true)?;
        keep_unless!(
            scan.newest < cutoff,
            "{} changed recently",
            scan.newest_path.display()
        );
        worktree_prune::inspect_scratch(path, *device, cutoff, false)?.check_recovery()
    }
}

/// How the rows are going to be used.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum View {
    /// One row per checkout, for the listing of every category.
    Summary,
    /// One row per folder, for `sweep --only scratch`.
    Folders,
    /// The folders `sweep clean --only scratch` would remove.
    Clean,
}

/// Rows for the folders untouched for `idle`.
pub(super) fn rows(
    home: &Path,
    keeps: &Keeps,
    idle: Duration,
    now: SystemTime,
    view: View,
) -> Result<Vec<Row>> {
    let cutoff = now.checked_sub(idle).context("age reaches before 1970")?;
    let days = idle.as_secs() / 86_400;
    let blank = |path: &Path, when| Row {
        what: What::Scratch,
        path: path.to_owned(),
        device: 0,
        identity: None,
        when,
        size: None,
        eligible_at: None,
        file_activity: None,
        settled: false,
        branch: None,
        plan: None,
    };
    let folders = Folders::list(home)?;
    let held = keeps.holds(&folders.all, now);
    let rows = tree_scan::parallel(&folders.candidates, |candidate| {
        let Candidate { path, device, .. } = candidate;
        if !tree_scan::last_change(path).is_ok_and(|time| time < cutoff) {
            return None;
        }
        let mut row = blank(path, When::Now);
        row.device = *device;
        match held(path) {
            Some(reason) => row.when = When::Waiting(reason),
            None => match decide_once(folders.check(candidate, cutoff)) {
                Ok(Ok(checked)) => {
                    row.identity = Some(checked.identity());
                    row.plan = checked.plan();
                }
                Ok(Err(kept)) if kept.blocker => row.when = When::Blocked(kept.reason),
                // Something in it changed or is in use: not an old folder.
                Ok(Err(_)) => return None,
                Err(error) => row.when = When::Failed(format!("{error:#}")),
            },
        }
        let mut largest = None;
        if let Ok(scan) = tree_scan::complete(path, *device, None, true) {
            row.size = scan.size;
            row.eligible_at = Some(scan.newest + idle);
            largest = scan.largest.as_ref().map(|(size, file)| {
                let file = file.strip_prefix(path).unwrap_or(file);
                format!("largest file: {} ({})", file.display(), human_size(*size))
            });
        }
        if matches!(row.when, When::Now) {
            // Few of its files are saved, so name the biggest one at stake.
            let listed = (view == View::Folders).then(|| {
                format!("untouched for {days} days; only `sweep clean --only scratch` removes it")
            });
            let details: Vec<_> = [listed.or(row.plan.clone()), largest]
                .into_iter()
                .flatten()
                .collect();
            let details = (!details.is_empty()).then(|| details.join("; "));
            match view {
                View::Folders => row.when = When::Waiting(details.unwrap_or_default()),
                View::Clean | View::Summary => row.plan = details,
            }
        }
        Some(row)
    });
    let rows = rows.into_iter().flatten();
    if view != View::Summary {
        return Ok(rows.collect());
    }
    let mut groups: BTreeMap<PathBuf, (usize, u64)> = BTreeMap::new();
    for row in rows {
        let scratch = row.path.parent().context("scratch folder has no parent")?;
        let (count, size) = groups.entry(scratch.to_owned()).or_default();
        *count += 1;
        *size = size.saturating_add(row.size.unwrap_or_default());
    }
    Ok(groups
        .into_iter()
        .map(|(path, (count, size))| Row {
            size: Some(size),
            ..blank(
                &path,
                When::Waiting(format!(
                    "{count} {} untouched for {days} days; review with \
                     `sweep clean --only scratch --dry-run`",
                    if count == 1 { "folder" } else { "folders" }
                )),
            )
        })
        .collect())
}

/// Remove the confirmed folders still untouched since `cutoff`, saving what
/// Git or a plain scratch root would lose first. Runs under the cleanup lock.
pub(super) fn clean(
    home: &Path,
    keeps: &Keeps,
    cutoff: SystemTime,
    chosen: &BTreeMap<PathBuf, (u64, u64)>,
) -> Result<()> {
    let folders = Folders::list(home)?;
    let held = keeps.holds(&folders.all, SystemTime::now());
    let bundles = salvage::bundles(home);
    let index = super::state_dir(home).join("saved.json");
    let checkouts = worktree_prune::dev_checkouts(&home.join("dev"))?;
    let store = salvage::Store {
        bundles: &bundles,
        note: String::new(),
        index: &index,
        checkouts: &checkouts,
    };
    let mut failures = Vec::new();
    for candidate in &folders.candidates {
        let path = &candidate.path;
        let Some(identity) = chosen.get(path) else {
            continue;
        };
        if let Some(reason) = held(path) {
            println!("Kept {}: {reason}", path.display());
            continue;
        }
        match decide_once(folders.check(candidate, cutoff)) {
            Ok(Ok(checked)) if checked.identity() != *identity => {
                println!("Kept {}: replaced after preview", path.display());
            }
            Ok(Ok(checked)) => match worktree_prune::remove_folder(path, checked, &store) {
                Ok(()) => println!("Removed {}", path.display()),
                Err(error) => failures.push(format!("{}: {error:#}", path.display())),
            },
            Ok(Err(kept)) => println!("Kept {}: {}", path.display(), kept.reason),
            Err(error) => failures.push(format!("{}: {error:#}", path.display())),
        }
    }
    ensure!(failures.is_empty(), "{}", failures.join("\n"));
    Ok(())
}

/// A registered Nix build link, and what it was when listed.
struct Link {
    path: PathBuf,
    checkout: PathBuf,
    target: PathBuf,
    modified: SystemTime,
}

/// The store path and age of a build link, or `None` when `path` is not one.
fn build_link(path: &Path) -> Result<Option<(PathBuf, SystemTime)>> {
    let info = match path.symlink_metadata() {
        Ok(info) => info,
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            return Ok(None);
        }
        Err(error) => return Err(error).with_context(|| format!("inspect {}", path.display())),
    };
    if !info.is_symlink() {
        return Ok(None);
    }
    let target = fs::read_link(path)?;
    Ok(target
        .starts_with("/nix/store")
        .then_some((target, info.modified()?)))
}

fn links(home: &Path, keeps: &Keeps) -> Result<Vec<Link>> {
    // Tests register links in their temporary home instead.
    let roots =
        std::env::var_os("SWEEP_NIX_ROOTS").map_or_else(|| PathBuf::from(NIX_ROOTS), PathBuf::from);
    let entries = match fs::read_dir(&roots) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error).with_context(|| format!("list {}", roots.display())),
    };
    let checkouts = worktree_prune::dev_checkouts(&home.join("dev"))?;
    let mut found = Vec::new();
    for entry in entries {
        // Nix's collector drops entries while this reads them.
        let Ok(path) = fs::read_link(entry?.path()) else {
            continue;
        };
        let checkout = checkouts.iter().find(|checkout| {
            path.starts_with(checkout.join(".scratch"))
                || (path.parent() == Some(checkout.as_path())
                    && path.file_name().is_some_and(|name| {
                        name == "result" || name.as_encoded_bytes().starts_with(b"result-")
                    }))
        });
        if let Some(checkout) = checkout
            && let Some((target, modified)) = build_link(&path)?
        {
            found.push(Link {
                checkout: checkout.clone(),
                path,
                target,
                modified,
            });
        }
    }
    if !found.is_empty() {
        // Workspace cleanup reports what it could not list. A link there could
        // only lose its hold, and a rebuild recreates it.
        let (mut all, _) = discover(home);
        all.extend(candidates(home, &all)?);
        let held = keeps.holds(&all, SystemTime::now());
        found.retain(|link| held(&link.path).is_none());
    }
    Ok(found)
}

fn link_age(keep: Option<Duration>) -> Duration {
    keep.unwrap_or(Duration::from_secs(LINK_DAYS * 86_400))
}

/// The Nix build links, each due `keep` after it was made.
pub(super) fn items(home: &Path, keeps: &Keeps, keep: Option<Duration>) -> Result<Vec<Item>> {
    Ok(links(home, keeps)?
        .into_iter()
        .map(|link| Item {
            what: What::NixLink,
            group: link.checkout,
            eligible_at: link.modified + link_age(keep),
            size: 0,
        })
        .collect())
}

/// Remove the links in each checkout due by its limit.
pub(super) fn remove_links(
    home: &Path,
    keeps: &Keeps,
    keep: Option<Duration>,
    limit: impl Fn(&Path) -> Option<SystemTime>,
) -> Result<()> {
    for link in links(home, keeps)? {
        let due = limit(&link.checkout).is_some_and(|at| link.modified + link_age(keep) <= at);
        // A rebuild replaces the link, so look again right before removing it.
        if due && build_link(&link.path)? == Some((link.target, link.modified)) {
            fs::remove_file(&link.path)
                .with_context(|| format!("remove {}", link.path.display()))?;
            println!("Removed Nix build link {}", link.path.display());
        }
    }
    Ok(())
}
