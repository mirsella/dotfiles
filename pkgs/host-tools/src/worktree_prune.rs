//! Shared safety checks for agent cleanup, plus OpenCode's and ~/dev's worktrees.
//!
//! OpenCode's git strategy creates detached worktrees under
//! ~/.local/share/opencode/worktree/<project id prefix>/<name> and never removes
//! them. Its saved inventory (the `worktree` table behind `GET /api/worktree`)
//! records every linked worktree it discovers, T3's included, so location is
//! the only ownership signal; its next refresh drops entries for removed folders.
//!
//! Linked worktrees under ~/dev belong to no tool. They go after a longer idle
//! period, and `git worktree lock` keeps one indefinitely.
//!
//! A candidate goes only when nothing uses it and Git work can be preserved.
//! That includes uncommitted changes and commits, branches or stashes that
//! would otherwise disappear. Changes to working files in a worktree's root
//! `.scratch/` are disposable and still count as activity.
//! The first pass checks every candidate in parallel; removal checks again
//! against fresh state.
use crate::salvage::{self, Refs, Save, Store, Watched};
use crate::{tree_scan, util};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fmt, fs,
    io::Write,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Component, Path, PathBuf},
    process::Command,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

/// A reason to keep a candidate. Any other error is a failure that fails the run.
///
/// A blocker is something that will not resolve on its own, such as unsaved or
/// unpushed work, found once the candidate is idle past its retention and
/// nothing uses it. Everything else is waiting: recent activity, an active
/// owner, a process inside or a deliberate lock.
#[derive(Debug, PartialEq)]
pub(crate) struct Kept {
    pub(crate) reason: String,
    pub(crate) blocker: bool,
    pub(crate) dependency: Option<PathBuf>,
    /// Activity already checked before the recovery plan was blocked.
    pub(crate) file_activity: Option<SystemTime>,
}

impl fmt::Display for Kept {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.reason)
    }
}

impl std::error::Error for Kept {}

pub(crate) fn keep(reason: impl Into<String>) -> anyhow::Error {
    Kept {
        reason: reason.into(),
        blocker: false,
        dependency: None,
        file_activity: None,
    }
    .into()
}

pub(crate) fn blocked(reason: impl Into<String>) -> anyhow::Error {
    Kept {
        reason: reason.into(),
        blocker: true,
        dependency: None,
        file_activity: None,
    }
    .into()
}

/// Treat `error` as a blocker, unless it already is a decision to keep.
fn blocked_by(what: impl std::fmt::Display, error: anyhow::Error) -> anyhow::Error {
    if error.is::<Kept>() {
        error
    } else {
        blocked(format!("{what}: {error:#}"))
    }
}

macro_rules! keep_unless {
    ($condition:expr, $($reason:tt)+) => {
        if !$condition {
            return Err($crate::worktree_prune::keep(format!($($reason)+)));
        }
    };
}
pub(crate) use keep_unless;

macro_rules! block_unless {
    ($condition:expr, $($reason:tt)+) => {
        if !$condition {
            return Err($crate::worktree_prune::blocked(format!($($reason)+)));
        }
    };
}

/// What both passes agreed on, or why to keep the candidate.
pub(crate) type Decision<T> = Result<std::result::Result<T, Kept>>;

/// Allow removal only when a fresh second check agrees with the first.
pub(crate) fn agree<T: PartialEq>(first: T, second: Result<T>) -> Decision<T> {
    decide_once(second.and_then(|second| {
        keep_unless!(second == first, "changed during inspection");
        Ok(second)
    }))
}

/// Turn one check's result into a decision: keep reasons stay, failures fail.
pub(crate) fn decide_once<T>(result: Result<T>) -> Decision<T> {
    match result {
        Ok(value) => Ok(Ok(value)),
        Err(error) => match error.downcast_ref::<Kept>() {
            Some(keep) => Ok(Err(Kept {
                reason: format!("{error:#}"),
                blocker: keep.blocker,
                dependency: keep.dependency.clone(),
                file_activity: keep.file_activity,
            })),
            None => Err(error),
        },
    }
}

/// An idle candidate that needs the user's attention before it can go.
#[derive(Debug, Clone, PartialEq)]
pub struct Blocked {
    pub path: PathBuf,
    pub reason: String,
}

/// Outcomes of one cleanup category; failures fail the whole run.
#[derive(Default)]
pub(crate) struct Report {
    removed: usize,
    kept: usize,
    blocked: Vec<Blocked>,
    failures: Vec<String>,
}

impl Report {
    pub(crate) fn settle<T>(
        &mut self,
        label: &str,
        path: &Path,
        dry_run: bool,
        decision: Decision<T>,
        remove: impl FnOnce(&Path, T) -> Result<()>,
    ) {
        let path_text = path.display();
        match decision {
            Ok(Err(Kept {
                reason, blocker, ..
            })) => {
                self.kept += 1;
                if blocker {
                    println!("Kept {label} {path_text}: {reason} [needs attention]");
                    self.blocked.push(Blocked {
                        path: path.to_owned(),
                        reason,
                    });
                } else {
                    println!("Kept {label} {path_text}: {reason}");
                }
            }
            Ok(Ok(_)) if dry_run => {
                self.removed += 1;
                println!("Would remove {label} {path_text}");
            }
            Ok(Ok(checked)) => match remove(path, checked) {
                Ok(()) => {
                    self.removed += 1;
                    println!("Removed {label} {path_text}");
                }
                Err(error) => self
                    .failures
                    .push(format!("remove {label} {path_text}: {error:#}")),
            },
            Err(error) => self
                .failures
                .push(format!("{label} {path_text}: {error:#}")),
        }
    }

    /// Print the totals, hand blockers to `blocked`, and fail on any failure.
    pub(crate) fn finish(
        self,
        label: &str,
        dry_run: bool,
        blocked: &mut Vec<Blocked>,
    ) -> Result<()> {
        println!(
            "{label}: {} {}, kept {} ({} need attention), failed {}",
            if dry_run { "would remove" } else { "removed" },
            self.removed,
            self.kept,
            self.blocked.len(),
            self.failures.len()
        );
        blocked.extend(self.blocked);
        ensure!(self.failures.is_empty(), "{}", self.failures.join("; "));
        Ok(())
    }
}

/// Real directories `depth` levels below a real, canonical root, with the
/// root's device; None when the root does not exist.
pub(crate) fn candidates(root: &Path, depth: usize) -> Result<Option<(u64, Vec<PathBuf>)>> {
    let metadata = match root.symlink_metadata() {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("inspect {}", root.display())),
    };
    ensure!(
        metadata.is_dir() && root.canonicalize()? == root,
        "{} is not a real directory",
        root.display()
    );
    let mut level = vec![root.to_path_buf()];
    for _ in 0..depth {
        let mut next = Vec::new();
        for directory in level {
            for entry in
                fs::read_dir(&directory).with_context(|| format!("read {}", directory.display()))?
            {
                let entry = entry?;
                // DirEntry::file_type never follows a symlink.
                if entry.file_type()?.is_dir() {
                    next.push(entry.path());
                }
            }
        }
        level = next;
    }
    level.sort();
    Ok(Some((metadata.dev(), level)))
}

/// A Git checkout found inside a candidate.
#[derive(Debug, PartialEq)]
pub(crate) struct Nested {
    path: PathBuf,
    head: Option<String>,
    common: PathBuf,
    admin: PathBuf,
    common_identity: (u64, u64),
    save_changes: bool,
    activity: Option<SystemTime>,
    /// A clean SwiftPM checkout whose missing object store has a local replica.
    swiftpm_cache: Option<PathBuf>,
    /// Remove the checkout registration separately when its repository survives.
    external_registration: bool,
    /// Its repository no longer has the registration `admin` named.
    orphan: bool,
}

/// What must not change between the two passes over a candidate, and what
/// removing it takes.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Fingerprint {
    device: u64,
    inode: u64,
    modified: Option<SystemTime>,
    /// In-place edits and Git activity outside the directory scan.
    pub(crate) file_activity: Option<SystemTime>,
    head: Option<String>,
    /// The candidate itself, when it is a linked worktree whose registration
    /// is gone.
    own_orphan: Option<Nested>,
    nested: Vec<Nested>,
    repos: Vec<Repository>,
    /// Work to save before removal.
    saves: Vec<Save>,
}

#[derive(Debug, PartialEq)]
struct Repository {
    repo: PathBuf,
    identity: (u64, u64),
    refs: Refs,
}

impl Fingerprint {
    pub(crate) fn identity(&self) -> (u64, u64) {
        (self.device, self.inode)
    }

    /// Whether the candidate is a linked worktree whose registration is gone.
    pub(crate) fn lost_registration(&self) -> bool {
        self.own_orphan.is_some()
    }

    /// Reject an offline recovery that cannot finish before any WIP is saved.
    pub(crate) fn check_recovery(self) -> Result<Self> {
        for save in &self.saves {
            if let Save::Repository { repo } = save {
                salvage::check_recovery_objects(repo).map_err(|error| Kept {
                    reason: format!("cannot save Git repository {}: {error:#}", repo.display()),
                    blocker: true,
                    dependency: None,
                    file_activity: self.file_activity,
                })?;
            }
        }
        Ok(self)
    }

    /// What removing it saves first, for the status listing.
    pub(crate) fn plan(&self) -> Option<String> {
        let (mut branches, mut repositories, mut sources, mut orphans) = (0, 0, 0, 0);
        for save in &self.saves {
            match save {
                Save::Wip { .. } => branches += 1,
                Save::Repository { .. } => repositories += 1,
                Save::Scratch(files) => sources += files.len(),
                Save::Orphan { files, .. } => orphans += usize::from(!files.is_empty()),
            }
        }
        let mut parts = Vec::new();
        if branches > 0 {
            parts.push(format!(
                "{branches} WIP branch{}",
                if branches == 1 { "" } else { "es" }
            ));
        }
        if repositories > 0 {
            parts.push(format!(
                "{repositories} {}",
                if repositories == 1 {
                    "Git repository"
                } else {
                    "Git repositories"
                }
            ));
        }
        if sources > 0 {
            parts.push(format!(
                "{sources} scratch file{}",
                if sources == 1 { "" } else { "s" }
            ));
        }
        if orphans > 0 {
            parts.push(format!(
                "the files of {orphans} checkout{} without Git metadata",
                if orphans == 1 { "" } else { "s" }
            ));
        }
        let last = parts.pop()?;
        Some(if parts.is_empty() {
            format!("saves {last} first")
        } else {
            format!("saves {} and {last} first", parts.join(", "))
        })
    }
}

pub(crate) fn mount_path(field: &[u8]) -> Result<PathBuf> {
    let mut path = Vec::new();
    let mut bytes = field.iter().copied();
    while let Some(byte) = bytes.next() {
        if byte == b'\\' {
            let digits = bytes.by_ref().take(3).collect::<Vec<_>>();
            ensure!(
                digits.len() == 3 && digits.iter().all(|digit| (b'0'..=b'7').contains(digit)),
                "invalid mountinfo path escape"
            );
            let byte = digits
                .into_iter()
                .fold(0u16, |n, d| n * 8 + u16::from(d - b'0'));
            path.push(u8::try_from(byte)?);
        } else {
            path.push(byte);
        }
    }
    Ok(PathBuf::from(OsStr::from_bytes(&path)))
}

fn local_mounts() -> Result<Vec<PathBuf>> {
    mounts_except_scratch_parent(None)
}

fn mounts_except_scratch_parent(parent: Option<&Path>) -> Result<Vec<PathBuf>> {
    let mountinfo = fs::read("/proc/self/mountinfo").context("read local mounts")?;
    let scratch = parent.filter(|path| {
        std::env::var_os("HOME")
            .is_some_and(|home| PathBuf::from(home).join("dev/scratch") == *path)
    });
    mountinfo
        .split(|&b| b == b'\n')
        .filter(|line| !line.is_empty())
        .filter(|line| {
            // Only the root of Predator's dedicated dataset may host tasks.
            // Bind-mounted subtrees, workspaces and nested mounts still block.
            !scratch.is_some_and(|path| scratch_mount(line, path))
        })
        .map(|line| {
            let field = line
                .split(|&b| b == b' ')
                .nth(4)
                .context("invalid mountinfo")?;
            mount_path(field)
        })
        .collect()
}

fn scratch_mount(line: &[u8], parent: &Path) -> bool {
    let mut fields = line.split(|&b| b == b' ');
    fields.nth(3) == Some(b"/")
        && fields.next() == Some(parent.as_os_str().as_encoded_bytes())
        && fields.any(|f| f == b"-")
        && fields.next() == Some(b"zfs")
        && fields.next() == Some(b"tank/scratch")
}

fn check_in_use(folder: &Path) -> Result<()> {
    let paths = tree_scan::processes(process_paths)?;
    check_usage(folder, &paths)
}

fn check_usage(folder: &Path, paths: &[tree_scan::ProcessPath]) -> Result<()> {
    if let Some(process) = paths
        .iter()
        .filter(|process| process.path.starts_with(folder))
        .min_by_key(|process| (!process.open_file, process.pid))
    {
        let usage = if process.open_file {
            "has an open file in it"
        } else {
            "runs from it or has its working directory in it"
        };
        return Err(keep(format!(
            "{} (PID {}) {usage}",
            process.name, process.pid
        )));
    }
    for mount in mounts_except_scratch_parent(folder.parent())? {
        keep_unless!(
            !mount.starts_with(folder) && folder.parent() != Some(&mount),
            "it or its parent is a mount point"
        );
    }
    Ok(())
}

use salvage::{common_dir, git};

fn git_bytes(cwd: &Path, args: &[&str]) -> Result<Vec<u8>> {
    util::command_output(salvage::command(cwd).args(args))
}

fn index_matches(git: &dyn Fn() -> Command, revision: &str) -> Result<bool> {
    // A resolved conflict can leave private blobs in the index even when its
    // staged tree matches HEAD. Ref recovery would not include those blobs.
    Ok(git()
        .args([
            "diff-index",
            "--cached",
            "--quiet",
            "--ignore-submodules=none",
            revision,
            "--",
        ])
        .status()?
        .success()
        && util::command_output(git().args(["ls-files", "--resolve-undo"]))?.is_empty())
}

/// The paths Git would lose: tracked changes and untracked files.
fn changes(checkout: &Path) -> Result<Vec<PathBuf>> {
    let output = git_bytes(
        checkout,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--no-renames",
            "--untracked-files=all",
            "--ignore-submodules=none",
        ],
    )?;
    // Renames are reported as separate paths so each is checked on its own.
    Ok(output
        .split(|&byte| byte == 0)
        .filter_map(|record| record.get(3..))
        .map(|path| PathBuf::from(OsStr::from_bytes(path)))
        .collect())
}

/// The newest in-place edit to a file Git would lose.
fn latest_change(checkout: &Path, paths: &[PathBuf]) -> Option<(SystemTime, PathBuf)> {
    paths
        .iter()
        .map(|path| checkout.join(path))
        .filter_map(|path| {
            let time = path.symlink_metadata().ok()?.modified().ok()?;
            Some((time, path))
        })
        .max_by_key(|(time, _)| *time)
}

/// Whether HEAD is reachable from a ref that survives worktree removal.
fn head_is_referenced(checkout: &Path) -> Result<bool> {
    // A checked-out branch keeps HEAD itself; only a detached HEAD needs
    // the history walk.
    let head = git(checkout, &["rev-parse", "--symbolic-full-name", "HEAD"])?;
    if head.starts_with("refs/heads/") {
        return Ok(true);
    }
    let refs = git_bytes(
        checkout,
        &[
            "for-each-ref",
            "--contains",
            "HEAD",
            "--format=%(refname)%00%(symref)",
            "--exclude=refs/bisect/*",
            "--exclude=refs/rewritten/*",
            "--exclude=refs/worktree/*",
        ],
    )?;
    // Aliases can point to per-worktree refs. A shared target is listed in its
    // own right, so only direct refs need to count here.
    Ok(refs
        .split(|&byte| byte == b'\n')
        .any(|line| line.ends_with(b"\0")))
}

fn identity(path: &Path) -> Result<(u64, u64)> {
    let metadata = path.symlink_metadata()?;
    Ok((metadata.dev(), metadata.ino()))
}

fn admin_dir(checkout: &Path) -> Result<PathBuf> {
    Ok(PathBuf::from(git(
        checkout,
        &["rev-parse", "--absolute-git-dir"],
    )?))
}

fn locked(checkout: &Path) -> Result<bool> {
    Ok(admin_dir(checkout)?.join("locked").try_exists()?)
}

fn registered_gitdir(admin: &Path) -> Result<PathBuf> {
    let pointer = admin.join("gitdir");
    let target = fs::read(&pointer).with_context(|| format!("read {}", pointer.display()))?;
    let target = target.strip_suffix(b"\n").unwrap_or(&target);
    ensure!(
        !target.contains(&0)
            && Path::new(OsStr::from_bytes(target)).file_name() == Some(OsStr::new(".git")),
        "invalid worktree pointer {}",
        pointer.display()
    );
    Ok(admin.join(OsStr::from_bytes(target)))
}

pub(crate) const T3_WORKTREES: &str = ".t3/worktrees";

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct StaleWorktree {
    checkout: PathBuf,
    admin: PathBuf,
}

impl StaleWorktree {
    fn common(&self) -> Result<&Path> {
        self.admin
            .parent()
            .and_then(Path::parent)
            .context("missing Git directory")
    }
}

/// A vanished T3 checkout no longer needs its local registration if the
/// index and checkout-only history contain nothing the shared refs don't.
fn safe_stale_worktree(
    root: &Path,
    common: &Path,
    stale: &StaleWorktree,
    removal_lock: bool,
) -> Result<bool> {
    let StaleWorktree { checkout, admin } = stale;
    let Ok(relative) = checkout.strip_prefix(root) else {
        return Ok(false);
    };
    let parts: Vec<_> = relative.components().collect();
    // T3 discovers project/name. The checkout can also be inside its disposable
    // .scratch directory, as when a task checks out a fork within its workspace.
    let t3_checkout = parts.len() == 2
        || matches!(parts.as_slice(), [_, _, Component::Normal(dir), _, ..] if *dir == ".scratch");
    if !t3_checkout
        || parts
            .iter()
            .any(|part| !matches!(part, Component::Normal(_)))
        || registered_gitdir(admin)? != checkout.join(".git")
        || !admin.symlink_metadata()?.is_dir()
        || !matches!(checkout.symlink_metadata(), Err(error) if error.kind() == std::io::ErrorKind::NotFound)
    {
        return Ok(false);
    }
    // Check the remaining path without following a symlink or a mount into a
    // different workspace store. Never infer absence on an offline disk.
    let Some(ancestor) = checkout.ancestors().skip(1).find(|path| {
        !matches!(path.symlink_metadata(), Err(error) if error.kind() == std::io::ErrorKind::NotFound)
    }) else {
        return Ok(false);
    };
    if !ancestor.starts_with(root)
        || ancestor.canonicalize()? != ancestor
        || ancestor.metadata()?.dev() != common.metadata()?.dev()
        || local_mounts()?
            .iter()
            .any(|mount| mount.starts_with(root) && checkout.starts_with(mount))
    {
        return Ok(false);
    }
    for entry in admin.read_dir()? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let known = match entry.file_name().to_str() {
            Some("refs") => kind.is_dir() && entry.path().read_dir()?.next().is_none(),
            Some("logs") => {
                kind.is_dir()
                    && entry.path().read_dir()?.all(|log| {
                        log.is_ok_and(|log| {
                            log.file_name() == "HEAD"
                                && log.file_type().is_ok_and(|kind| kind.is_file())
                        })
                    })
            }
            Some("HEAD" | "ORIG_HEAD" | "COMMIT_EDITMSG" | "commondir" | "gitdir" | "index") => {
                kind.is_file()
            }
            Some("locked") if removal_lock => {
                kind.is_file() && fs::read_to_string(entry.path())? == REMOVING
            }
            _ => false, // Locks, in-progress Git operations and private refs.
        };
        if !known {
            return Ok(false);
        }
    }
    let command = || {
        let mut git = salvage::repository_command(common);
        git.env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_GRAFT_FILE", "")
            .env("GIT_NO_REPLACE_OBJECTS", "1");
        git
    };
    let head = fs::read_to_string(admin.join("HEAD"))?;
    let Some(branch) = head.trim_end().strip_prefix("ref: refs/heads/") else {
        return Ok(false);
    };
    let branch = format!("refs/heads/{branch}");
    let index = admin.join("index");
    if !index.is_file()
        || fs::read_to_string(admin.join("commondir"))?.trim_end() != "../.."
        || util::command_output(command().args(["rev-parse", "--show-ref-format"]))? != b"files\n"
        || !command()
            .args(["show-ref", "--verify", "--quiet", &branch])
            .status()?
            .success()
        || !index_matches(
            &|| {
                let mut git = command();
                git.env("GIT_INDEX_FILE", &index);
                git
            },
            &branch,
        )?
    {
        return Ok(false);
    }
    let mut commits = BTreeSet::new();
    for (name, reflog) in [("logs/HEAD", true), ("ORIG_HEAD", false)] {
        let records = match fs::read_to_string(admin.join(name)) {
            Ok(records) => records,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        for line in records.lines() {
            let mut fields = line.split(' ');
            for _ in 0..if reflog { 2 } else { 1 } {
                let Some(commit) = fields.next() else {
                    return Ok(false);
                };
                if !matches!(commit.len(), 40 | 64)
                    || !commit.bytes().all(|byte| byte.is_ascii_hexdigit())
                {
                    return Ok(false);
                }
                if commit.bytes().any(|byte| byte != b'0') {
                    commits.insert(commit.to_owned());
                }
            }
        }
    }
    for commits in commits.into_iter().collect::<Vec<_>>().chunks(256) {
        if !util::command_output(
            command()
                .args(["rev-list", "--max-count=1"])
                .args(commits)
                .args(["--not", "--branches", "--tags", "--remotes"]),
        )?
        .is_empty()
        {
            return Ok(false);
        }
    }
    Ok(true)
}

fn verify_worktree_list(
    common: &Path,
    listed: &[&Path],
    t3_root: Option<&Path>,
) -> Result<BTreeSet<StaleWorktree>> {
    let registrations = common.join("worktrees");
    let mut stale = BTreeSet::new();
    match registrations.symlink_metadata() {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(stale),
        result => ensure!(
            result?.is_dir(),
            "invalid worktree directory {}",
            registrations.display()
        ),
    }
    for entry in fs::read_dir(registrations)? {
        let entry = entry?;
        if entry.file_type()?.is_file() {
            continue;
        }
        let target = registered_gitdir(&entry.path())?;
        let checkout = target
            .parent()
            .context("worktree pointer has no checkout")?;
        ensure!(
            listed.contains(&checkout)
                || checkout
                    .canonicalize()
                    .is_ok_and(|path| listed.contains(&path.as_path())),
            "Git omitted the worktree registration {} for {}",
            entry.path().display(),
            checkout.display()
        );
        let valid = if target.symlink_metadata().is_ok_and(|info| info.is_file()) {
            admin_dir(checkout)?.canonicalize()? == entry.path().canonicalize()?
        } else if let Some(root) = t3_root {
            let registration = StaleWorktree {
                checkout: checkout.to_owned(),
                admin: entry.path(),
            };
            safe_stale_worktree(root, common, &registration, false)? && stale.insert(registration)
        } else {
            false
        };
        ensure!(
            valid,
            "worktree registration {} has no matching checkout at {}",
            entry.path().display(),
            checkout.display()
        );
    }
    Ok(stale)
}

fn t3_worktree_root() -> Option<PathBuf> {
    let home = fs::canonicalize(std::env::var_os("HOME")?).ok()?;
    Some(home.join(T3_WORKTREES))
}

fn check_outside_worktrees(
    candidate: &Path,
    repo: &Path,
    separate_git_dir: bool,
) -> Result<BTreeSet<StaleWorktree>> {
    let mut command = salvage::command(if separate_git_dir { candidate } else { repo });
    if separate_git_dir {
        command
            .arg("--git-dir")
            .arg(repo)
            .arg("--work-tree")
            .arg(candidate);
    }
    let unreadable = |error: anyhow::Error| {
        blocked(format!(
            "cannot verify worktrees for {}: {error:#}",
            repo.display()
        ))
    };
    let output = util::command_output(command.args(["worktree", "list", "--porcelain", "-z"]))
        .map_err(unreadable)?;
    let listed: Vec<_> = output
        .split(|&byte| byte == 0)
        .filter_map(|field| field.strip_prefix(b"worktree "))
        .map(|path| Path::new(OsStr::from_bytes(path)))
        .collect();
    let common = if separate_git_dir {
        repo.to_owned()
    } else {
        common_dir(repo).map_err(unreadable)?
    };
    let stale = verify_worktree_list(&common, &listed, t3_worktree_root().as_deref())
        .map_err(unreadable)?;
    if let Some(outside) = listed
        .into_iter()
        .map(|path| path.canonicalize().unwrap_or_else(|_| path.to_owned()))
        .find(|path| {
            !path.starts_with(candidate)
                && !(separate_git_dir && path == repo)
                && !stale
                    .iter()
                    .any(|registration| &registration.checkout == path)
        })
    {
        return Err(Kept {
            reason: format!(
                "nested {} has a worktree outside at {}",
                repo.display(),
                outside.display()
            ),
            blocker: true,
            dependency: Some(outside),
            file_activity: None,
        }
        .into());
    }
    Ok(stale)
}

/// Compare raw bytes with Git blobs, without relying on cached index stats or
/// Git attributes that can make different working files appear clean.
fn matches_swiftpm_files(checkout: &Path, git: &dyn Fn() -> Command, head: &str) -> Result<bool> {
    let tree = util::command_output(git().args(["ls-tree", "-r", "-z", "--full-tree", head]))?;
    let mut files = Vec::new();
    for record in tree
        .split(|&byte| byte == 0)
        .filter(|record| !record.is_empty())
    {
        let mut fields = record.splitn(2, |&byte| byte == b'\t');
        let (Some(entry), Some(path)) = (fields.next(), fields.next()) else {
            return Ok(false);
        };
        let Some(hash) = entry
            .strip_prefix(b"100644 blob ")
            .or_else(|| entry.strip_prefix(b"100755 blob "))
        else {
            return Ok(false);
        };
        let path = Path::new(OsStr::from_bytes(path));
        let metadata = checkout.join(path).symlink_metadata()?;
        if !metadata.is_file() || (metadata.mode() & 0o100 != 0) != entry.starts_with(b"100755 ") {
            return Ok(false);
        }
        files.push((path, hash));
    }
    for chunk in files.chunks(128) {
        let hashes = util::command_output(
            git()
                .args(["hash-object", "--no-filters", "--"])
                .args(chunk.iter().map(|(path, _)| path)),
        )?;
        let hashes = hashes.strip_suffix(b"\n").unwrap_or(&hashes);
        if !hashes
            .split(|&byte| byte == b'\n')
            .eq(chunk.iter().map(|(_, hash)| *hash))
        {
            return Ok(false);
        }
    }
    Ok(true)
}

/// A separate path on the same filesystem might be a bind mount of workspace
/// data. Require a common mount in that case, and no mounts inside the mirror.
fn independent_mirror_mounts(workspace: &Path, mirror: &Path) -> Result<bool> {
    let mounts = local_mounts()?;
    Ok(!mounts.iter().any(|mount| mount.starts_with(mirror))
        && (workspace.metadata()?.dev() != mirror.metadata()?.dev()
            || !mounts
                .iter()
                .any(|mount| workspace.starts_with(mount) != mirror.starts_with(mount))))
}

/// An external object store must not read data through an alternate or symlink.
fn independent_objects(directory: &Path) -> Result<bool> {
    if !directory.symlink_metadata()?.is_dir() {
        return Ok(false);
    }
    for entry in directory.read_dir()? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_dir() {
            if !independent_objects(&entry.path())? {
                return Ok(false);
            }
        } else if !kind.is_file()
            || matches!(
                entry.file_name().to_str(),
                Some("alternates" | "http-alternates")
            )
            || entry.path().extension() == Some(OsStr::new("promisor"))
        {
            return Ok(false);
        }
    }
    Ok(true)
}

fn swiftpm_clone_metadata(admin: &Path, mirror: &Path) -> Result<bool> {
    let description = mirror.join("description");
    if admin.join("description").try_exists()?
        && (!description.symlink_metadata()?.is_file()
            || fs::read(admin.join("description"))? != fs::read(description)?)
    {
        return Ok(false);
    }
    for directory in ["hooks", "info"] {
        let entries = match admin.join(directory).read_dir() {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            let generated = if directory == "hooks" {
                Path::new(&name).extension() == Some(OsStr::new("sample"))
            } else {
                name == "exclude"
            };
            let template = mirror.join(directory).join(&name);
            if !generated
                || !entry.file_type()?.is_file()
                || !template.symlink_metadata().is_ok_and(|info| info.is_file())
                || fs::read(entry.path())? != fs::read(template)?
            {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

fn swiftpm_clone_config(checkout: &Path, origin: &Path, default_name: &str) -> Result<bool> {
    let config = git_bytes(checkout, &["config", "--local", "--null", "--list"])?;
    let mut keys = BTreeSet::new();
    let mut has_origin = false;
    let branch_remote = format!("branch.{default_name}.remote");
    let branch_merge = format!("branch.{default_name}.merge");
    let default_ref = format!("refs/heads/{default_name}");
    for item in config
        .split(|&byte| byte == 0)
        .filter(|item| !item.is_empty())
    {
        let mut pair = item.splitn(2, |&byte| byte == b'\n');
        let (Some(key), Some(value)) = (pair.next(), pair.next()) else {
            return Ok(false);
        };
        let generated = match key {
            b"core.repositoryformatversion" => matches!(value, b"0" | b"1"),
            b"extensions.objectformat" => value == b"sha256",
            b"core.bare" | b"core.fsmonitor" => value == b"false",
            b"core.filemode" | b"core.logallrefupdates" | b"core.symlinks" | b"core.longpaths" => {
                matches!(value, b"true" | b"false")
            }
            b"remote.origin.url" => {
                has_origin = value == origin.as_os_str().as_bytes();
                has_origin
            }
            b"remote.origin.fetch" => value == b"+refs/heads/*:refs/remotes/origin/*",
            key if key == branch_remote.as_bytes() => value == b"origin",
            key if key == branch_merge.as_bytes() => value == default_ref.as_bytes(),
            _ => false,
        };
        if !generated || !keys.insert(key) {
            return Ok(false);
        }
    }
    Ok(has_origin)
}

fn swiftpm_clone_history(
    mirror: &Path,
    default_name: &str,
    git: &dyn Fn() -> Command,
    head: &str,
) -> Result<bool> {
    const REF_FORMAT: &str = "--format=%(refname)%09%(objectname)%09%(symref)";
    let default = format!("refs/heads/{default_name}");
    let origin_head = format!("refs/remotes/origin/{default_name}");
    let mirror_refs = git_bytes(mirror, &["for-each-ref", REF_FORMAT])?;
    let mirror_refs: BTreeMap<_, _> = std::str::from_utf8(&mirror_refs)?
        .lines()
        .map(|line| line.split_once('\t').context("invalid SwiftPM mirror ref"))
        .collect::<Result<_>>()?;
    let refs = util::command_output(git().args(["for-each-ref", REF_FORMAT]))?;
    for line in std::str::from_utf8(&refs)?.lines() {
        let (name, value) = line
            .split_once('\t')
            .context("invalid SwiftPM checkout ref")?;
        let (source, target) = if name == "refs/remotes/origin/HEAD" {
            (default.clone(), origin_head.as_str())
        } else if let Some(branch) = name.strip_prefix("refs/remotes/origin/") {
            (format!("refs/heads/{branch}"), "")
        } else if name == default || name.starts_with("refs/tags/") {
            (name.to_owned(), "")
        } else {
            return Ok(false);
        };
        let Some((tip, "")) = mirror_refs
            .get(source.as_str())
            .and_then(|r| r.split_once('\t'))
        else {
            return Ok(false);
        };
        if value.split_once('\t') != Some((tip, target)) {
            return Ok(false);
        }
    }
    let tips = mirror_refs
        .values()
        .filter_map(|value| value.split_once('\t').map(|(tip, _)| tip));
    Ok(util::command_output(
        git()
            .args([
                "rev-list",
                "--max-count=1",
                "--single-worktree",
                "--all",
                "--reflog",
                head,
                "--not",
            ])
            .args(tips),
    )?
    .is_empty())
}

/// Return the object store that proves this broken SwiftPM checkout has
/// nothing to save. Keep other broken repositories for manual repair.
fn reproducible_swiftpm(
    workspace: &Path,
    checkout: &Path,
    cache: &Path,
) -> Result<Option<PathBuf>> {
    let Some(checkouts) = checkout.parent().filter(|path| path.ends_with("checkouts")) else {
        return Ok(None);
    };
    let state = checkouts
        .parent()
        .context("missing SwiftPM build directory")?;
    let admin = checkout.join(".git");
    let objects = admin.join("objects");
    let alternates = objects.join("info/alternates");
    if !admin.symlink_metadata()?.is_dir() || !alternates.symlink_metadata()?.is_file() {
        return Ok(None);
    }
    let alternate = fs::read(&alternates)?;
    let alternate = alternate.strip_suffix(b"\n").unwrap_or(&alternate);
    let alternate = Path::new(OsStr::from_bytes(alternate));
    if !alternate.is_absolute()
        || !alternate.starts_with(workspace)
        || alternate
            .components()
            .any(|part| part == Component::ParentDir)
        || alternate.file_name() != Some(OsStr::new("objects"))
        || !matches!(alternate.symlink_metadata(), Err(error) if error.kind() == std::io::ErrorKind::NotFound)
    {
        return Ok(None);
    }
    let Some(missing_mirror) = alternate.parent().filter(|repo| {
        repo.parent()
            .is_some_and(|parent| parent.ends_with("repositories"))
    }) else {
        return Ok(None);
    };
    // Nothing may be hidden by replacing GIT_OBJECT_DIRECTORY for inspection.
    for (directory, allowed) in [
        (&objects, &["info", "pack"][..]),
        (&objects.join("info"), &["alternates"][..]),
        (&objects.join("pack"), &[][..]),
    ] {
        if !directory.symlink_metadata()?.is_dir() {
            return Ok(None);
        }
        for entry in directory.read_dir()? {
            if !entry?
                .file_name()
                .to_str()
                .is_some_and(|name| allowed.contains(&name))
            {
                return Ok(None);
            }
        }
    }
    // A pin describes committed files, not a local override, ongoing Git
    // operation or private worktree. Only an ordinary generated clone qualifies.
    for entry in admin.read_dir()? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let known = match entry.file_name().to_str() {
            Some("hooks" | "info" | "logs" | "objects" | "refs") => kind.is_dir(),
            Some("HEAD" | "config" | "description" | "index" | "packed-refs") => kind.is_file(),
            _ => false,
        };
        if !known {
            return Ok(None);
        }
    }
    let state: serde_json::Value =
        serde_json::from_slice(&fs::read(state.join("workspace-state.json"))?)?;
    let dependencies = state["object"]["dependencies"]
        .as_array()
        .context("missing SwiftPM dependencies")?;
    let mut matching = dependencies.iter().filter(|dependency| {
        dependency["subpath"].as_str().map(OsStr::new) == checkout.file_name()
    });
    let Some(dependency) = matching.next().filter(|_| matching.next().is_none()) else {
        return Ok(None);
    };
    let head = fs::read_to_string(admin.join("HEAD"))?;
    let head = head.trim_end();
    let Some(url) = dependency["packageRef"]["location"].as_str() else {
        return Ok(None);
    };
    if dependency["basedOn"] != serde_json::Value::Null
        || dependency["packageRef"]["kind"] != "remoteSourceControl"
        || dependency["state"]["name"] != "sourceControlCheckout"
        || dependency["state"]["checkoutState"]["revision"].as_str() != Some(head)
        || !matches!(head.len(), 40 | 64)
        || !head.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Ok(None);
    }
    let mirror = cache
        .join(
            missing_mirror
                .file_name()
                .context("missing SwiftPM cache name")?,
        )
        .canonicalize()?;
    let replica = mirror.join("objects");
    if mirror.starts_with(workspace)
        || workspace.starts_with(&mirror)
        || !independent_mirror_mounts(workspace, &mirror)?
        || !independent_objects(&replica)?
        || admin_dir(&mirror)? != mirror
        || common_dir(&mirror)? != mirror
        || git(&mirror, &["rev-parse", "--is-bare-repository"])? != "true"
        || git(
            &mirror,
            &["config", "--local", "--get", "remote.origin.url"],
        )? != url
        || !swiftpm_clone_metadata(&admin, &mirror)?
    {
        return Ok(None);
    }
    let default = salvage::git(&mirror, &["symbolic-ref", "HEAD"])?;
    let Some(default_name) = default.strip_prefix("refs/heads/") else {
        return Ok(None);
    };
    if !swiftpm_clone_config(checkout, missing_mirror, default_name)? {
        return Ok(None);
    }
    let git = || {
        let mut git = salvage::command(checkout);
        git.env("GIT_OBJECT_DIRECTORY", &replica)
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_GRAFT_FILE", "")
            .env("GIT_NO_REPLACE_OBJECTS", "1");
        git
    };
    if !util::command_output(git().args([
        "status",
        "--porcelain=v1",
        "--untracked-files=all",
        "--ignored",
        "--ignore-submodules=none",
    ]))?
    .is_empty()
        || !index_matches(&git, head)?
        || admin.join("logs/refs/stash").try_exists()?
        || !swiftpm_clone_history(&mirror, default_name, &git, head)?
    {
        return Ok(None);
    }
    util::command_output(git().args(["fsck", "--full", "--no-dangling"]))?;
    Ok(matches_swiftpm_files(checkout, &git, head)?.then_some(replica))
}

fn swiftpm_cache() -> Option<PathBuf> {
    std::env::var_os("XDG_CACHE_HOME")
        .filter(|path| Path::new(path).is_absolute())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")))
        .map(|path| path.join("org.swift.swiftpm/repositories"))
}

/// Prove that a linked checkout's registration is gone while its repository
/// is still there. Returns the repository and the missing registration, or
/// None when the checkout is broken some other way.
fn lost_registration(
    candidate: &Path,
    removed_admin: Option<&Path>,
    checkout: &Path,
) -> Result<Option<(PathBuf, PathBuf)>> {
    let missing = |path: &Path| match path.symlink_metadata() {
        Ok(_) => Ok(false),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(error) => Err(error).with_context(|| format!("inspect {}", path.display())),
    };
    let dot = checkout.join(".git");
    if !dot.symlink_metadata()?.is_file() {
        return Ok(None);
    }
    let Ok(admin) = linked_admin(checkout) else {
        return Ok(None);
    };
    let Some(registrations) = admin.parent() else {
        return Ok(None);
    };
    if registrations.file_name() != Some(OsStr::new("worktrees"))
        || !matches!(admin.components().next_back(), Some(Component::Normal(_)))
        || !missing(&admin)?
    {
        return Ok(None);
    }
    let common = registrations.parent().context("missing Git directory")?;
    let common = common
        .canonicalize()
        .with_context(|| format!("its repository {} is unavailable", common.display()))?;
    let actual = util::command_output(salvage::repository_command(&common).args([
        "rev-parse",
        "--path-format=absolute",
        "--git-common-dir",
    ]))
    .with_context(|| format!("read its repository {}", common.display()))?;
    ensure!(
        Path::new(OsStr::from_bytes(actual.trim_ascii_end())).canonicalize()? == common,
        "{} is not a Git repository",
        common.display()
    );
    // Commits only the lost registration named may still be in there.
    ensure!(
        !common.starts_with(candidate)
            && !removed_admin.is_some_and(|admin| common.starts_with(admin)),
        "its repository {} would be removed too, and its lost history cannot be checked",
        common.display()
    );
    let registrations = common.join("worktrees");
    if !missing(&registrations)? {
        for entry in fs::read_dir(&registrations)
            .with_context(|| format!("read {}", registrations.display()))?
        {
            let entry = entry?;
            if entry.file_type()?.is_file() {
                continue;
            }
            let target = registered_gitdir(&entry.path())?;
            ensure!(
                target.canonicalize().unwrap_or(target) != dot,
                "{} is registered as {}, not as its .git file says",
                checkout.display(),
                entry.path().display()
            );
        }
    }
    Ok(Some((common, admin)))
}

/// Without its registration, Git can't tell a checkout's edits from its
/// commits. Its files may be the only copy, so save them even in a cache or a
/// linked worktree's root scratch. `error` is why Git could not read it, and
/// stands unless the missing registration is all that is wrong.
fn check_orphan(
    candidate: &Path,
    removed_admin: Option<&Path>,
    checkout: &Path,
    cutoff: SystemTime,
    save_changes: bool,
    discard_scratch: bool,
    error: anyhow::Error,
) -> Result<(Nested, Save)> {
    let (common, admin) = match lost_registration(candidate, removed_admin, checkout) {
        Ok(Some(lost)) => lost,
        Ok(None) => return Err(error),
        Err(proof) => {
            return Err(error.context(format!("cannot rely on its files alone: {proof:#}")));
        }
    };
    let files = salvage::orphan::inspect(checkout, discard_scratch)?;
    let newest = files.newest();
    if let Some((time, path)) = newest {
        keep_unless!(
            time < cutoff,
            "{} changed recently",
            checkout.join(path).display()
        );
    }
    let nested = Nested {
        path: checkout.to_owned(),
        head: None,
        common_identity: identity(&common)?,
        common,
        admin,
        save_changes,
        activity: newest.map(|(time, _)| time),
        swiftpm_cache: None,
        external_registration: false,
        orphan: true,
    };
    let save = Save::Orphan {
        checkout: checkout.to_owned(),
        files,
    };
    Ok((nested, save))
}

/// Whether a cached checkout holds only the commit Cargo downloaded, as in
/// `git/checkouts/<dependency>/<commit>` of a Cargo home. Cargo names the
/// folder after that commit, so one still on it, with no other branch, tag or
/// stash, has no local commits. Its history can be incomplete.
fn is_cargo_download(checkout: &Path, head: &str) -> Result<bool> {
    let in_checkouts = checkout
        .parent()
        .and_then(Path::parent)
        .is_some_and(|dir| dir.ends_with("git/checkouts"));
    let named_after_head = checkout
        .file_name()
        .and_then(OsStr::to_str)
        .is_some_and(|name| name.len() >= 7 && head.starts_with(name));
    if !in_checkouts || !named_after_head || !checkout.join(".cargo-ok").is_file() {
        return Ok(false);
    }
    let refs = git(
        checkout,
        &[
            "for-each-ref",
            "--format=%(objectname)",
            "--exclude=refs/remotes/",
        ],
    )?;
    Ok(refs.lines().all(|commit| commit == head))
}

/// Inspect a nested checkout and save Git history; working-file changes
/// are disposable in caches and a linked worktree's root scratch.
fn check_nested(
    candidate: &Path,
    removed_admin: Option<&Path>,
    checkout: &Path,
    cutoff: SystemTime,
    save_changes: bool,
) -> Result<(Nested, Vec<Save>)> {
    let name = checkout.display();
    let unreadable = |error| blocked_by(format_args!("cannot inspect nested {name}"), error);
    // Git falls back to an enclosing repository when this one is broken.
    let top = match git(checkout, &["rev-parse", "--show-toplevel"]) {
        Ok(top) => top,
        Err(error) => {
            let (nested, save) = check_orphan(
                candidate,
                removed_admin,
                checkout,
                cutoff,
                save_changes,
                false,
                error,
            )
            .map_err(unreadable)?;
            return Ok((nested, vec![save]));
        }
    };
    block_unless!(
        Path::new(&top).canonicalize().ok().as_deref() == Some(checkout),
        "nested {name} is not a working Git checkout"
    );
    // A lock is deliberate, so it keeps the parent without asking for attention.
    keep_unless!(
        !locked(checkout).map_err(unreadable)?,
        "nested {name} is locked"
    );
    let git_activity = git_activity(checkout);
    if let Some((time, path)) = &git_activity
        && *time >= cutoff
    {
        return Err(keep(format!("{} changed recently", path.display())));
    }
    let (status, swiftpm_cache) = match changes(checkout) {
        Ok(status) => (status, None),
        Err(error) => {
            let Some(cache) = swiftpm_cache() else {
                return Err(unreadable(error));
            };
            match reproducible_swiftpm(candidate, checkout, &cache) {
                Ok(Some(replica)) => (Vec::new(), Some(replica)),
                Ok(None) => return Err(unreadable(error)),
                Err(proof) => {
                    return Err(unreadable(
                        error.context(format!("SwiftPM check failed: {proof:#}")),
                    ));
                }
            }
        }
    };
    let file_activity = latest_change(checkout, &status);
    if let Some((time, path)) = &file_activity
        && *time >= cutoff
    {
        return Err(keep(format!("{} changed recently", path.display())));
    }
    let head = git(checkout, &["rev-parse", "--verify", "--quiet", "HEAD"]).ok();
    let common = common_dir(checkout).map_err(unreadable)?;
    let admin = admin_dir(checkout).map_err(unreadable)?;
    let in_admin = removed_admin.is_some_and(|path| common.starts_with(path));
    let local_repo = in_admin || common.starts_with(candidate);
    let stale = if in_admin {
        check_outside_worktrees(candidate, &common, true)?
    } else if local_repo {
        check_outside_worktrees(candidate, checkout, false)?
    } else {
        BTreeSet::new()
    };
    let nested = Nested {
        path: checkout.to_owned(),
        head: head.clone(),
        common: common.clone(),
        swiftpm_cache,
        // A submodule or separate Git dir is not a linked worktree.
        external_registration: !local_repo && admin.join("commondir").try_exists()?,
        orphan: false,
        admin,
        common_identity: identity(&common)?,
        save_changes,
        activity: file_activity
            .map(|(time, _)| time)
            .max(git_activity.map(|(time, _)| time)),
    };
    let mut saves = Vec::new();
    if nested.swiftpm_cache.is_some() {
        return Ok((nested, saves));
    }
    if local_repo
        && !save_changes
        && stale.is_empty()
        && let Some(head) = &head
        && is_cargo_download(checkout, head).map_err(unreadable)?
    {
        return Ok((nested, saves));
    }
    if save_changes && !status.is_empty() {
        saves.extend(salvage::plan_dirty(checkout, &status, &common).map_err(unreadable)?);
    }
    if saves.is_empty() && head.is_some() && !head_is_referenced(checkout).map_err(unreadable)? {
        saves.push(Save::Wip {
            checkout: checkout.to_owned(),
            repo: common.clone(),
            dirty: false,
        });
    }
    if local_repo {
        // Its repository goes too, with its branches, tags and stash: save it
        // when any of that exists nowhere else.
        let mut unpushed = vec!["rev-list", "--count", "--single-worktree", "--all"];
        if head.is_some() {
            unpushed.push("HEAD");
        }
        unpushed.extend(["--not", "--remotes"]);
        let unpushed = git(checkout, &unpushed).map_err(unreadable)?;
        let stash =
            git(checkout, &["for-each-ref", "--count=1", "refs/stash"]).map_err(unreadable)?;
        if !saves.is_empty() || unpushed != "0" || !stash.is_empty() || !stale.is_empty() {
            saves.push(Save::Repository { repo: common });
        }
    }
    Ok((nested, saves))
}

/// Git can't report edited paths or resolve worktree locks until the common
/// repository works. Only for repairs, check every file's age conservatively
/// and read worktree registrations directly before changing any repository.
fn check_repair_idle(
    folder: &Path,
    device: u64,
    cutoff: SystemTime,
    checkouts: &[(PathBuf, bool)],
) -> Result<()> {
    for (checkout, _) in checkouts {
        let dot = checkout.join(".git");
        let admin = if dot.symlink_metadata()?.is_file() {
            // Every file's age is checked below.
            if lost_registration(folder, None, checkout)?.is_some() {
                continue;
            }
            linked_admin(checkout)?
        } else {
            dot
        };
        let admin = admin.canonicalize()?;
        keep_unless!(
            !admin.join("locked").try_exists()?,
            "nested {} is locked",
            checkout.display()
        );
        if let Some((time, path)) = admin_activity(&admin) {
            keep_unless!(time < cutoff, "{} changed recently", path.display());
        }
    }
    let mut pending = vec![folder.to_owned()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let meta = entry.metadata()?;
            keep_unless!(
                meta.dev() == device,
                "{} is on another filesystem",
                entry.path().display()
            );
            if meta.is_dir() {
                pending.push(entry.path());
            } else {
                keep_unless!(
                    meta.modified()? < cutoff,
                    "{} changed recently",
                    entry.path().display()
                );
            }
        }
    }
    Ok(())
}

/// Git requires a refs directory even when every ref is packed. Prove that
/// the packed refs alone account for the object store before recreating it.
/// Unreachable work, missing objects or an incomplete HEAD must stop cleanup.
fn repair_packed_refs(folder: &Path, checkout: &Path) -> Result<()> {
    let repo = checkout.join(".git");
    let refs = repo.join("refs");
    ensure!(repo.symlink_metadata()?.is_dir(), "Git directory moved");
    ensure!(repo.canonicalize()? == repo, "Git directory moved");
    let before = identity(&repo)?;
    let temp = tempfile::tempdir()?;
    let probe = temp.path();
    fs::create_dir(probe.join("refs"))?;
    for file in ["HEAD", "packed-refs"] {
        let source = repo.join(file);
        ensure!(source.symlink_metadata()?.is_file(), "not a regular {file}");
        fs::copy(source, probe.join(file))?;
    }
    let objects = repo.join("objects");
    ensure!(
        objects.symlink_metadata()?.is_dir(),
        "missing local object store"
    );
    std::os::unix::fs::symlink(&objects, probe.join("objects"))?;
    let verify = |args: &[&str]| -> Result<()> {
        let output = salvage::repository_command(probe).args(args).output()?;
        ensure!(
            output.status.success() && output.stderr.is_empty() && output.stdout.is_empty(),
            "packed refs did not pass git {} ({}): {}",
            args[0],
            output.status,
            String::from_utf8_lossy(if output.stderr.is_empty() {
                &output.stdout
            } else {
                &output.stderr
            })
            .lines()
            .next()
            .unwrap_or_default()
        );
        Ok(())
    };
    verify(&["cat-file", "-e", "HEAD^{commit}"])?;
    verify(&[
        "fsck",
        "--full",
        "--no-reflogs",
        "--unreachable",
        "--no-progress",
    ])?;
    // The shared scan predates fsck. A process could have entered since.
    check_usage(folder, &process_paths()?)?;
    ensure!(
        identity(&repo)? == before && repo.canonicalize()? == repo,
        "Git directory changed"
    );
    fs::create_dir(&refs)?;
    println!(
        "Restored missing {} after verifying packed refs",
        refs.display()
    );
    Ok(())
}

pub(crate) fn inspect_scratch(
    folder: &Path,
    device: u64,
    cutoff: SystemTime,
    repair: bool,
) -> Result<Fingerprint> {
    let mut checked = inspect(folder, device, cutoff, false, repair)?;
    // At a Git root the checkout's own ignore rules and WIP policy win.
    if !checked.nested.iter().any(|entry| entry.path == folder)
        && !checked.repos.iter().any(|entry| entry.repo == folder)
    {
        let files = salvage::scratch::inspect(folder)
            .map_err(|error| blocked(format!("cannot save scratch sources: {error:#}")))?;
        let newest = files.values().map(|file| file.modified()).max();
        keep_unless!(
            newest.is_none_or(|at| at < cutoff),
            "scratch source changed recently"
        );
        checked.file_activity = checked.file_activity.max(newest);
        checked.saves.push(Save::Scratch(files));
    }
    Ok(checked)
}

pub(crate) fn inspect_tree(
    folder: &Path,
    device: u64,
    cutoff: SystemTime,
    linked: bool,
) -> Result<Fingerprint> {
    inspect(folder, device, cutoff, linked, false)
}

/// Walk a candidate without following symlinks: nothing modified since
/// `cutoff` and no mount or process inside, then one filesystem, everything
/// readable and every nested Git checkout safe to lose. A linked worktree has
/// its own `.git` file on top. The walk finishes before anything is reported
/// as a blocker, so only an idle candidate asks for attention.
fn inspect(
    folder: &Path,
    device: u64,
    cutoff: SystemTime,
    linked: bool,
    repair: bool,
) -> Result<Fingerprint> {
    let metadata = folder.symlink_metadata()?;
    keep_unless!(
        metadata.is_dir() && metadata.dev() == device,
        "not a local directory"
    );
    keep_unless!(tree_scan::last_change(folder)? < cutoff, "changed recently");
    check_in_use(folder)?;
    let own_git = linked.then(|| folder.join(".git"));
    let scan = if tree_scan::remembering() {
        tree_scan::complete(folder, device, own_git.as_deref(), false)?
    } else {
        // Most candidates changed recently: stop at the first sign of it.
        std::sync::Arc::new(tree_scan::scan(
            folder,
            device,
            own_git.as_deref(),
            Some(cutoff),
            false,
        )?)
    };
    keep_unless!(!scan.vanished, "changed while it was being read");
    keep_unless!(
        scan.newest < cutoff,
        "{} changed recently",
        scan.newest_path.display()
    );
    if let Some(first) = scan.problems.first() {
        return Err(blocked(match scan.problems.len() {
            1 => first.clone(),
            count => format!("{first} (and {} more)", count - 1),
        }));
    }
    if let Some(first) = scan.unreadable.first() {
        return Err(blocked(match scan.unreadable.len() {
            1 => format!("{} is not readable", first.display()),
            count => format!(
                "{} is not readable (and {} more)",
                first.display(),
                count - 1
            ),
        }));
    }
    let mut nested = Vec::new();
    let mut saves = Vec::new();
    let mut own_orphan = None;
    let removed_admin = match linked.then(|| admin_dir(folder)).transpose() {
        Ok(admin) => admin,
        Err(error) => {
            let (orphan, save) = check_orphan(folder, None, folder, cutoff, true, true, error)
                .map_err(|error| blocked_by("Git cannot inspect it", error))?;
            own_orphan = Some(orphan);
            saves.push(save);
            None
        }
    };
    let mut problems = Vec::new();
    // A linked checkout can sort before its common repository. Repair all
    // eligible directory shells first, then run the ordinary checks on both.
    if repair {
        let mut repairs = Vec::new();
        for (checkout, _) in &scan.checkouts {
            let repo = checkout.join(".git");
            if repo.symlink_metadata()?.is_dir()
                && !repo.join("refs").try_exists()?
                && repo.join("packed-refs").try_exists()?
            {
                repairs.push(checkout);
            }
        }
        if !repairs.is_empty() {
            check_repair_idle(folder, device, cutoff, &scan.checkouts)
                .map_err(|error| blocked_by("cannot verify activity before Git repair", error))?;
        }
        for checkout in repairs {
            if let Err(error) = repair_packed_refs(folder, checkout) {
                if error.is::<Kept>() {
                    return Err(error);
                }
                problems.push(format!("cannot repair {}: {error:#}", checkout.display()));
            }
        }
    }
    for (checkout, save_changes) in &scan.checkouts {
        match decide_once(check_nested(
            folder,
            removed_admin.as_deref(),
            checkout,
            cutoff,
            *save_changes,
        ))? {
            Ok((found, save)) => {
                nested.push(found);
                saves.extend(save);
            }
            Err(reason) if reason.blocker && reason.dependency.is_none() => {
                problems.push(reason.reason)
            }
            Err(reason) => return Err(reason.into()),
        }
    }
    block_unless!(problems.is_empty(), "{}", problems.join("; "));

    for repo in &scan.bare {
        let identify = (|| {
            Ok::<_, anyhow::Error>((
                common_dir(repo)?,
                git(repo, &["rev-parse", "--is-bare-repository"])?,
            ))
        })()
        .map_err(|error| {
            blocked(format!(
                "cannot identify the Git repository at {}: {error:#}",
                repo.display()
            ))
        })?;
        block_unless!(
            identify.0 == *repo
                && (identify.1 == "true"
                    || nested
                        .iter()
                        .any(|checkout| checkout.common == *repo && checkout.admin == *repo)),
            "cannot identify the Git repository at {}",
            repo.display()
        );
        check_outside_worktrees(folder, repo, false)?;
    }
    let mut repositories = scan.bare.clone();
    if let Some(admin) = removed_admin {
        repositories.extend(check_scratch_modules(folder, &admin)?);
    }
    let mut repos = Vec::new();
    for repo in repositories {
        let refs = salvage::refs(&repo).map_err(|error| {
            blocked(format!(
                "cannot inspect repository {}: {error:#}",
                repo.display()
            ))
        })?;
        if !refs.is_empty()
            || saves
                .iter()
                .any(|save| matches!(save, Save::Wip { repo: source, .. } if source == &repo))
        {
            saves.push(Save::Repository { repo: repo.clone() });
        }
        repos.push(Repository {
            identity: identity(&repo)?,
            repo,
            refs,
        });
    }
    saves.sort();
    saves.dedup();
    Ok(Fingerprint {
        device: metadata.dev(),
        inode: metadata.ino(),
        modified: Some(metadata.modified()?),
        file_activity: own_orphan
            .iter()
            .chain(&nested)
            .filter_map(|checkout| checkout.activity)
            .max(),
        head: None,
        own_orphan,
        nested,
        repos,
        saves,
    })
}

/// Git's verdict on a linked worktree: its HEAD, and what removing it saves.
#[derive(Debug, Default)]
pub(crate) struct Verdict {
    head: String,
    saves: Vec<Save>,
    file_activity: Option<SystemTime>,
}

/// What a linked worktree's removal must save, and its HEAD. A worktree Git
/// cannot read is broken, not removable.
pub(crate) fn check_git(worktree: &Path, cutoff: SystemTime) -> Result<Verdict> {
    check_git_unchecked(worktree, cutoff)
        .map_err(|error| blocked_by("Git cannot inspect it", error))
}

fn check_git_unchecked(worktree: &Path, cutoff: SystemTime) -> Result<Verdict> {
    let admin = admin_dir(worktree)?;
    keep_unless!(
        !admin.join("locked").try_exists()?,
        "locked with git worktree lock"
    );
    let mut status = changes(worktree)?;
    let file_activity = latest_change(worktree, &status);
    if let Some((time, path)) = &file_activity
        && *time >= cutoff
    {
        return Err(keep(format!("{} changed recently", path.display())));
    }
    // Scratch changes still count for activity, but are not saved, and
    // neither are submodules under scratch.
    for entry in git_bytes(worktree, &["ls-files", "--stage", "-z"])?.split(|&byte| byte == 0) {
        if !entry.starts_with(b"160000 ") {
            continue;
        }
        let tab = entry
            .iter()
            .position(|&byte| byte == b'\t')
            .context("gitlink has no path")?;
        let path = Path::new(OsStr::from_bytes(&entry[tab + 1..]));
        if !path.starts_with(".scratch") {
            block_unless!(
                !worktree.join(path).join(".git").try_exists()?,
                "has initialized submodules"
            );
        }
    }
    status.retain(|path| !path.starts_with(".scratch"));
    if worktree.join(".gitmodules").exists() {
        let modules = git(
            worktree,
            &[
                "submodule",
                "status",
                "--recursive",
                "--",
                ".",
                ":(top,exclude).scratch",
            ],
        )?;
        block_unless!(
            modules.lines().all(|line| line.starts_with('-')),
            "has initialized submodules"
        );
    }
    check_scratch_modules(worktree, &admin)?;
    let head = git(worktree, &["rev-parse", "--verify", "HEAD"])?;
    let repo = common_dir(worktree)?;
    let mut saves = Vec::new();
    if !status.is_empty() {
        saves.extend(salvage::plan_dirty(worktree, &status, &repo)?);
    }
    // A detached HEAD that no shared ref can reach needs saving.
    if saves.is_empty() && !head_is_referenced(worktree)? {
        saves.push(Save::Wip {
            checkout: worktree.to_owned(),
            repo,
            dirty: false,
        });
    }
    Ok(Verdict {
        head,
        saves,
        file_activity: file_activity.map(|(time, _)| time),
    })
}

/// Git removes the worktree's admin directory too. It can still hold
/// submodule repositories after their gitlinks and checkouts were removed.
fn check_scratch_modules(worktree: &Path, admin: &Path) -> Result<Vec<PathBuf>> {
    let mut modules = vec![admin.join("modules")];
    let mut repos = Vec::new();
    let scratch = worktree.join(".scratch");
    while let Some(directory) = modules.pop() {
        let info = match directory.symlink_metadata() {
            Ok(info) => info,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        block_unless!(
            info.is_dir(),
            "unexpected submodule metadata at {}",
            directory.display()
        );
        let config = directory.join("config");
        if directory.join("HEAD").is_file() && config.is_file() {
            let configured = util::command_output(
                salvage::command(worktree)
                    .args(["config", "--null", "--file"])
                    .arg(&config)
                    .args(["--get", "core.worktree"]),
            )
            .with_context(|| format!("locate the checkout for {}", directory.display()))?;
            let path = directory.join(OsStr::from_bytes(
                configured
                    .strip_suffix(&[0])
                    .context("unterminated core.worktree")?,
            ));
            // An old checkout may not exist to canonicalize.
            let path = path.canonicalize().unwrap_or_else(|_| {
                let mut resolved = PathBuf::new();
                for component in path.components() {
                    if component == Component::ParentDir {
                        resolved.pop();
                    } else {
                        resolved.push(component);
                    }
                }
                resolved
            });
            block_unless!(
                path.starts_with(&scratch),
                "has submodule metadata for {} outside root .scratch/",
                path.display()
            );
            if directory.join("worktrees").try_exists()? {
                check_outside_worktrees(worktree, &directory, true)?;
            }
            modules.push(directory.join("modules"));
            repos.push(directory);
        } else {
            for entry in directory.read_dir()? {
                let entry = entry?;
                if entry.file_type()?.is_dir() {
                    modules.push(entry.path());
                }
            }
        }
    }
    repos.sort();
    Ok(repos)
}

/// What a worktree's check learns without its owner's state, so it can run
/// while that state loads.
pub(crate) struct Precheck {
    recent: bool,
    /// No `.git` file: a plain folder among the worktrees, checked like scratch.
    plain: bool,
    locked: bool,
    activity: Option<(SystemTime, PathBuf)>,
    /// Git's verdict, worked out only for a worktree idle by every other sign.
    git: Option<Result<Verdict>>,
}

pub(crate) fn precheck_worktree(worktree: &Path, cutoff: SystemTime) -> Result<Precheck> {
    let recent = tree_scan::last_change(worktree)? >= cutoff;
    let plain = !worktree.join(".git").is_file();
    let locked = !plain && locked(worktree).unwrap_or(false);
    let activity = if plain { None } else { git_activity(worktree) };
    let idle = !recent && !locked && activity.as_ref().is_none_or(|(time, _)| *time < cutoff);
    let git = idle.then(|| {
        if plain {
            Ok(Verdict::default())
        } else {
            check_git(worktree, cutoff)
        }
    });
    Ok(Precheck {
        recent,
        plain,
        locked,
        activity,
        git,
    })
}

impl Precheck {
    /// Idle by every owner-free sign, and Git can account for everything.
    pub(crate) fn idle_and_clean(&self) -> bool {
        matches!(self.git, Some(Ok(_)))
    }
}

/// A linked worktree goes when nothing uses it, after saving what Git would
/// lose. Cheap signs come first and the tree walk last, only for a worktree
/// that is idle and unowned: it visits build outputs too. Waiting reasons win
/// over Git's verdict, so only an idle, unused worktree asks for attention.
/// `owner` keeps it while an owner still uses it.
pub(crate) fn check_worktree(
    worktree: &Path,
    device: u64,
    cutoff: SystemTime,
    owner: impl FnOnce() -> Result<()>,
    precheck: Option<Precheck>,
) -> Result<Fingerprint> {
    let precheck = match precheck {
        Some(precheck) => precheck,
        None => precheck_worktree(worktree, cutoff)?,
    };
    keep_unless!(!precheck.recent, "changed recently");
    owner()?;
    if precheck.plain {
        return inspect_tree(worktree, device, cutoff, false);
    }
    keep_unless!(!precheck.locked, "locked with git worktree lock");
    if let Some((time, path)) = &precheck.activity {
        keep_unless!(*time < cutoff, "{} changed recently", path.display());
    }
    let tree = inspect_tree(worktree, device, cutoff, true)?;
    if tree.own_orphan.is_some() {
        // Its files are all that is left to save; Git has no verdict on it.
        return Ok(tree);
    }
    let verdict = precheck
        .git
        .context("an idle worktree has Git's verdict")??;
    let mut saves = tree.saves;
    saves.extend(verdict.saves);
    saves.sort();
    saves.dedup();
    Ok(Fingerprint {
        head: Some(verdict.head),
        saves,
        file_activity: tree.file_activity.max(verdict.file_activity),
        ..tree
    })
}

fn linked_admin(worktree: &Path) -> Result<PathBuf> {
    let pointer = fs::read(worktree.join(".git"))?;
    let path = pointer
        .strip_prefix(b"gitdir: ")
        .context("invalid worktree pointer")?;
    Ok(worktree.join(OsStr::from_bytes(path.trim_ascii_end())))
}

/// When Git last worked in a linked worktree. Its HEAD and reflog live in the
/// repository's administrative folder, outside the tree walk. The index is
/// left out: any `git status`, including a Git UI opened only to look,
/// rewrites it.
pub(crate) fn git_activity(worktree: &Path) -> Option<(SystemTime, PathBuf)> {
    admin_activity(&linked_admin(worktree).ok()?)
}

fn admin_activity(admin: &Path) -> Option<(SystemTime, PathBuf)> {
    ["HEAD", "logs/HEAD"]
        .into_iter()
        .filter_map(|name| {
            let path = admin.join(name);
            let time = path.symlink_metadata().ok()?.modified().ok()?;
            Some((time, path))
        })
        .max_by_key(|(time, _)| *time)
}

/// The reason in the `locked` file of a worktree sweep is deleting.
const REMOVING: &str = "sweep is removing this worktree";

/// Hold an exact registration until its checkout is gone. Git's general
/// `worktree prune` may leave a recent registration behind.
struct RemovalLock<'a> {
    checkout: &'a Path,
    admin: &'a Path,
}

impl<'a> RemovalLock<'a> {
    fn acquire(
        checkout: &'a Path,
        admin: &'a Path,
        common: &Path,
        head: Option<&str>,
    ) -> Result<Self> {
        let still_registered = || {
            Ok::<_, anyhow::Error>(
                registered_gitdir(admin)?.canonicalize()? == checkout.join(".git"),
            )
        };
        ensure!(
            admin.parent() == Some(common.join("worktrees").as_path())
                && admin_dir(checkout)? == admin
                && common_dir(checkout)? == common
                && still_registered()?,
            "{} is no longer a registered linked worktree",
            checkout.display()
        );
        util::command_output(
            salvage::command(common)
                .args(["worktree", "lock", "--reason", REMOVING, "--"])
                .arg(checkout),
        )
        .with_context(|| format!("lock worktree {}", checkout.display()))?;
        let lock = Self { checkout, admin };
        ensure!(
            still_registered()?
                && git(checkout, &["rev-parse", "--verify", "HEAD"])
                    .ok()
                    .as_deref()
                    == head,
            "{} changed while sweep locked it",
            checkout.display()
        );
        Ok(lock)
    }

    fn acquire_stale(stale: &'a StaleWorktree, root: &Path) -> Result<Self> {
        let StaleWorktree { checkout, admin } = stale;
        let common = stale.common()?;
        ensure!(
            admin.symlink_metadata()?.is_dir(),
            "invalid stale worktree directory"
        );
        let mut marker = fs::File::create_new(admin.join("locked"))
            .with_context(|| format!("lock stale worktree {}", checkout.display()))?;
        let lock = Self { checkout, admin };
        if let Err(error) = marker.write_all(REMOVING.as_bytes()) {
            fs::remove_file(admin.join("locked"))
                .with_context(|| format!("remove incomplete lock for {}", checkout.display()))?;
            return Err(error.into());
        }
        ensure!(
            safe_stale_worktree(root, common, stale, true)?
                && fs::read_to_string(admin.join("locked"))? == REMOVING,
            "{} changed while sweep locked its stale registration",
            checkout.display()
        );
        Ok(lock)
    }

    fn verify_still_stale(&self) -> Result<()> {
        ensure!(
            matches!(self.checkout.symlink_metadata(), Err(error) if error.kind() == std::io::ErrorKind::NotFound)
                && fs::read_to_string(self.admin.join("locked"))? == REMOVING
                && registered_gitdir(self.admin)? == self.checkout.join(".git"),
            "{} reappeared or its stale registration changed during cleanup",
            self.checkout.display()
        );
        Ok(())
    }

    fn forget(self) -> Result<()> {
        ensure!(
            !self.checkout.try_exists()?,
            "{} reappeared during cleanup",
            self.checkout.display()
        );
        salvage::remove_tree(self.admin)
    }
}

impl Drop for RemovalLock<'_> {
    fn drop(&mut self) {
        let lock = self.admin.join("locked");
        if fs::read_to_string(&lock).is_ok_and(|reason| reason.trim_end() == REMOVING)
            && let Err(error) = fs::remove_file(&lock)
        {
            eprintln!("host-tools: unlock {}: {error}", self.checkout.display());
        }
    }
}

fn remove_checked_tree(
    workspace: &Path,
    workspace_lock: Option<RemovalLock<'_>>,
    checked: &Fingerprint,
    saved_refs: BTreeMap<PathBuf, Refs>,
) -> Result<()> {
    let removed_admin = workspace_lock.as_ref().map(|lock| lock.admin);
    let linked = removed_admin.is_some() || checked.own_orphan.is_some();
    let own_git = linked.then(|| workspace.join(".git"));
    let scan = tree_scan::scan(workspace, checked.device, own_git.as_deref(), None, false)?;
    if let Some(path) = scan.unreadable.first() {
        return Err(blocked(format!("{} is not readable", path.display())));
    }
    let mut repositories = scan.bare.clone();
    if let Some(admin) = removed_admin {
        repositories.extend(check_scratch_modules(workspace, admin)?);
    }
    ensure!(
        !scan.vanished
            && scan.problems.is_empty()
            && scan
                .checkouts
                .iter()
                .map(|(path, save_changes)| (path, *save_changes))
                .eq(checked
                    .nested
                    .iter()
                    .map(|nested| (&nested.path, nested.save_changes)))
            && repositories
                .iter()
                .eq(checked.repos.iter().map(|repo| &repo.repo)),
        "{} changed Git layout while sweep saved it",
        workspace.display()
    );
    let locks = checked
        .nested
        .iter()
        .filter(|nested| nested.external_registration)
        .map(|nested| {
            RemovalLock::acquire(
                &nested.path,
                &nested.admin,
                &nested.common,
                nested.head.as_deref(),
            )
        })
        .collect::<Result<Vec<_>>>()?;
    let mut stale_worktrees = BTreeSet::new();
    for nested in checked.own_orphan.iter().chain(&checked.nested) {
        if nested.orphan {
            ensure!(
                lost_registration(workspace, removed_admin, &nested.path)?
                    .is_some_and(|(common, admin)| common == nested.common && admin == nested.admin)
                    && identity(&nested.common)? == nested.common_identity,
                "the repository of {} changed while sweep saved its files",
                nested.path.display()
            );
            continue;
        }
        ensure!(
            common_dir(&nested.path)? == nested.common
                && admin_dir(&nested.path)? == nested.admin
                && identity(&nested.common)? == nested.common_identity,
            "{} changed while sweep saved it",
            nested.path.display()
        );
        let in_admin = removed_admin.is_some_and(|admin| nested.common.starts_with(admin));
        if in_admin || nested.common.starts_with(workspace) {
            let repo = if in_admin {
                &nested.common
            } else {
                &nested.path
            };
            let stale = check_outside_worktrees(workspace, repo, in_admin)?;
            ensure!(
                stale.is_empty() || saved_refs.contains_key(&nested.common),
                "unsaved refs for stale worktree at {}",
                nested.common.display()
            );
            stale_worktrees.extend(stale);
        }
    }
    for repo in &checked.repos {
        ensure!(
            identity(&repo.repo)? == repo.identity,
            "{} was replaced",
            repo.repo.display()
        );
        if !saved_refs.contains_key(&repo.repo) {
            ensure!(
                salvage::verified_refs(&repo.repo)?.is_empty(),
                "{} has unsaved refs",
                repo.repo.display()
            );
        }
        let in_admin = removed_admin.is_some_and(|admin| repo.repo.starts_with(admin));
        if in_admin || repo.repo.starts_with(workspace) {
            let stale = check_outside_worktrees(workspace, &repo.repo, in_admin)?;
            ensure!(
                stale.is_empty() || saved_refs.contains_key(&repo.repo),
                "unsaved refs for stale worktree at {}",
                repo.repo.display()
            );
            stale_worktrees.extend(stale);
        }
    }
    for (repo, refs) in &saved_refs {
        ensure!(
            salvage::verified_refs(repo)? == *refs,
            "{} changed after saving its refs",
            repo.display()
        );
    }
    let root = t3_worktree_root();
    let stale_locks = stale_worktrees
        .iter()
        .map(|stale| {
            RemovalLock::acquire_stale(stale, root.as_deref().context("missing T3 worktree root")?)
        })
        .collect::<Result<Vec<_>>>()?;
    for common in stale_worktrees
        .iter()
        .map(StaleWorktree::common)
        .collect::<Result<BTreeSet<_>>>()?
    {
        ensure!(
            saved_refs.get(common) == Some(&salvage::refs(common)?),
            "{} changed while sweep checked its stale worktrees",
            common.display()
        );
    }
    for nested in &checked.nested {
        let Some(replica) = &nested.swiftpm_cache else {
            continue;
        };
        let cache = swiftpm_cache().context("SwiftPM cache location has changed")?;
        ensure!(
            reproducible_swiftpm(workspace, &nested.path, &cache)?.as_ref() == Some(replica),
            "{} is no longer reproducible from the local SwiftPM cache",
            nested.path.display()
        );
        println!(
            "Verified reproducible SwiftPM checkout {}",
            nested.path.display()
        );
    }
    ensure!(
        identity(workspace)? == (checked.device, checked.inode),
        "{} was moved or replaced while sweep saved it",
        workspace.display()
    );
    check_in_use(workspace)?;
    for save in &checked.saves {
        if let Save::Scratch(files) = save {
            ensure!(
                &salvage::scratch::inspect(workspace)? == files,
                "scratch sources changed while sweep saved {}",
                workspace.display()
            );
        }
        if let Save::Orphan { checkout, files } = save {
            ensure!(
                files.unchanged(checkout)?,
                "{} changed while sweep saved its files",
                checkout.display()
            );
        }
    }
    for lock in &stale_locks {
        lock.verify_still_stale()?;
    }
    for lock in &stale_locks {
        println!(
            "Dropping stale worktree registration for {}",
            lock.checkout.display()
        );
    }
    println!("Deleting {}", workspace.display());
    salvage::remove_tree(workspace)?;
    for lock in locks {
        lock.forget()?;
    }
    if let Some(lock) = workspace_lock {
        lock.forget()?;
    }
    Ok(())
}

fn remove(
    worktree: &Path,
    checked: Fingerprint,
    store: &Store<'_>,
    expected_common: Option<&Path>,
) -> Result<Option<Watched>> {
    let common = common_dir(worktree)?;
    ensure!(
        expected_common.is_none_or(|expected| expected == common),
        "{} no longer belongs to the repository that listed it",
        worktree.display()
    );
    let admin = admin_dir(worktree)?;
    let lock = RemovalLock::acquire(worktree, &admin, &common, checked.head.as_deref())?;
    let saved_refs = salvage::apply(worktree, &checked.saves, store, true)?;
    let watched = salvage::watch(worktree, &common);
    // Like Git, a tree inspected clean must still be clean: a late edit
    // would otherwise go unsaved.
    let saved_dirty = checked.saves.iter().any(
        |save| matches!(save, Save::Wip { checkout, dirty: true, .. } if checkout == worktree),
    );
    if !saved_dirty {
        let mut late = changes(worktree)?;
        late.retain(|path| !path.starts_with(".scratch"));
        ensure!(
            late.is_empty(),
            "{} changed while sweep saved it",
            worktree.display()
        );
    }
    remove_checked_tree(worktree, Some(lock), &checked, saved_refs)?;
    Ok(watched)
}

/// Remove a checked plain folder after saving what it holds.
pub(crate) fn remove_folder(folder: &Path, checked: Fingerprint, store: &Store<'_>) -> Result<()> {
    let saved_refs = salvage::apply(folder, &checked.saves, store, false)?;
    remove_checked_tree(folder, None, &checked, saved_refs)
}

/// Keep a folder an OpenCode session used since `since`; `sessions` holds
/// each session directory's latest update, from `session_activity`.
pub(crate) fn check_sessions(
    sessions: &[(PathBuf, SystemTime)],
    folder: &Path,
    since: SystemTime,
) -> Result<()> {
    keep_unless!(
        !sessions
            .iter()
            .any(|(directory, updated)| *updated >= since && directory.starts_with(folder)),
        "an OpenCode session used it recently"
    );
    Ok(())
}

/// Programs, working directories and open files of every other process we can
/// inspect. A running program is mapped, so no descriptor shows it.
/// Our own descriptors, such as a scan's open directories, do not count.
pub(crate) fn process_paths() -> Result<Vec<tree_scan::ProcessPath>> {
    let own = std::process::id();
    let own_exe = fs::read_link("/proc/self/exe").ok();
    let mut paths = Vec::new();
    for entry in fs::read_dir("/proc")? {
        let entry = entry?;
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        if pid == own {
            continue;
        }
        // Processes exit or belong to other users; both are expected.
        let process = entry.path();
        let exe = fs::read_link(process.join("exe")).ok();
        // A child this process forked but has not yet replaced with Git or
        // another program still holds every descriptor it inherited.
        if exe.is_some() && exe == own_exe && parent(&process) == Some(own) {
            continue;
        }
        let name: Arc<str> = exe
            .as_deref()
            .and_then(|exe| {
                exe.file_name()
                    .map(|name| name.to_string_lossy().into_owned())
            })
            .or_else(|| {
                fs::read_to_string(process.join("comm"))
                    .ok()
                    .map(|name| name.trim_end().to_owned())
            })
            .unwrap_or_else(|| "process".into())
            .into();
        let mut record = |path, open_file| {
            paths.push(tree_scan::ProcessPath {
                pid,
                name: name.clone(),
                path,
                open_file,
            });
        };
        if let Ok(cwd) = fs::read_link(process.join("cwd")) {
            record(cwd, false);
        }
        if let Some(exe) = exe {
            record(exe, false);
        }
        let Ok(descriptors) = fs::read_dir(process.join("fd")) else {
            continue;
        };
        for descriptor in descriptors.flatten() {
            if let Ok(target) = fs::read_link(descriptor.path())
                && target.is_absolute()
            {
                record(target, true);
            }
        }
    }
    Ok(paths)
}

fn parent(process: &Path) -> Option<u32> {
    let stat = fs::read_to_string(process.join("stat")).ok()?;
    let (_, fields) = stat.rsplit_once(')')?;
    fields.split_whitespace().nth(1)?.parse().ok()
}

/// Read running processes now, before checks run Git inside candidates.
pub(crate) fn preload() -> Result<()> {
    tree_scan::processes(process_paths).map(drop)
}

/// What a cleanup candidate is: it sets the retention and how removal works.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    TaskScratch,
    T3Scratch,
    T3Worktree,
    OpenCode,
    Dev,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Self::TaskScratch => "Task scratch",
            Self::T3Scratch => "T3 scratch",
            Self::T3Worktree => "T3 worktree",
            Self::OpenCode => "OpenCode worktree",
            Self::Dev => "~/dev worktree",
        }
    }

    pub fn plural(self) -> &'static str {
        match self {
            Self::TaskScratch => "Task scratch",
            Self::T3Scratch => "T3 scratch",
            Self::T3Worktree => "T3 worktrees",
            Self::OpenCode => "OpenCode worktrees",
            Self::Dev => "~/dev worktrees",
        }
    }

    pub(crate) fn linked(self) -> bool {
        matches!(self, Self::T3Worktree | Self::OpenCode | Self::Dev)
    }

    /// Whether checking it needs T3's state: T3 threads run in ~/dev too.
    pub(crate) fn needs_t3(self) -> bool {
        !matches!(self, Self::OpenCode)
    }
}

/// A workspace the cleanup may remove.
#[derive(Clone, Debug)]
pub(crate) struct Candidate {
    pub(crate) kind: Kind,
    pub(crate) path: PathBuf,
    pub(crate) device: u64,
    dev: Option<DevRegistration>,
}

#[derive(Clone, Debug)]
struct DevRegistration {
    root: Arc<Path>,
    common: Arc<Path>,
}

fn remove_candidate(
    candidate: &Candidate,
    checked: Fingerprint,
    store: &Store<'_>,
) -> Result<Option<Watched>> {
    let Candidate {
        kind, path, dev, ..
    } = candidate;
    let dot_git = path.join(".git");
    if let Some(DevRegistration { root, common }) = dev {
        // Losing the Git link must never turn a ~/dev worktree into scratch.
        ensure!(
            checked.head.is_some() && is_git_link(&dot_git),
            "{} is no longer a linked worktree",
            path.display()
        );
        ensure!(
            !local_mounts()?
                .iter()
                .any(|mount| mount_below(root, mount) && path.starts_with(mount)),
            "{} is under a mount point within ~/dev",
            path.display()
        );
        remove(path, checked, store, Some(common))
    } else if kind.linked() && dot_git.is_file() && checked.own_orphan.is_none() {
        remove(path, checked, store, None)
    } else {
        remove_folder(path, checked, store)?;
        Ok(None)
    }
}

/// Folders `depth` levels below `root`, such as ~/dev/scratch's entries.
pub(crate) fn folder_candidates(kind: Kind, root: &Path, depth: usize) -> Result<Vec<Candidate>> {
    let Some((device, folders)) = candidates(root, depth)? else {
        return Ok(Vec::new());
    };
    Ok(folders
        .into_iter()
        // A dedicated scratch filesystem can have its own Trash. Its contents
        // have a separate retention policy and are never workspaces.
        .filter(|path| {
            kind != Kind::TaskScratch
                || !path.file_name().is_some_and(|s| {
                    let name = s.as_encoded_bytes();
                    name == b".Trash" || name.starts_with(b".Trash-") || name == b"lost+found"
                })
        })
        .map(|path| Candidate {
            kind,
            path,
            device,
            dev: None,
        })
        .collect())
}

/// Drop OpenCode project folders its removed worktrees left empty.
pub(crate) fn tidy_opencode(root: &Path) -> Result<()> {
    if !root.is_dir() {
        return Ok(());
    }
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() && fs::read_dir(entry.path())?.next().is_none() {
            fs::remove_dir(entry.path())?;
        }
    }
    Ok(())
}

/// The first pass over every candidate: in parallel, sharing scans and the
/// process list. `held` names what the user holds back.
pub(crate) fn first_pass(
    candidates: &[Candidate],
    cutoff: SystemTime,
    held: &(dyn Fn(&Path) -> Option<String> + Sync),
    check: &(dyn Fn(&Candidate, SystemTime) -> Result<Fingerprint> + Sync),
) -> Vec<Decision<Fingerprint>> {
    let _memory = tree_scan::remember();
    if let Err(error) = preload() {
        let reason = format!("{error:#}");
        return candidates
            .iter()
            .map(|_| Err(anyhow::anyhow!("read running processes: {reason}")))
            .collect();
    }
    tree_scan::parallel(candidates, |candidate| match held(&candidate.path) {
        Some(reason) => Ok(Err(Kept {
            reason,
            blocker: false,
            dependency: None,
            file_activity: None,
        })),
        None => decide_once(check(candidate, cutoff)),
    })
}

/// Check each candidate the first pass would remove again, against fresh
/// state, remove it when both agree, and record every outcome. A parent
/// waiting on an outside checkout can be rechecked once that checkout goes.
#[allow(clippy::too_many_arguments)]
pub(crate) fn confirm<'a>(
    candidates: &[Candidate],
    first: Vec<Decision<Fingerprint>>,
    cutoff: SystemTime,
    check: &dyn Fn(&Candidate, SystemTime) -> Result<Fingerprint>,
    dry_run: bool,
    reports: &mut BTreeMap<Kind, Report>,
    store: &dyn Fn(&Path) -> Store<'a>,
    watched: &mut Vec<Watched>,
) {
    let mut pending: Vec<_> = candidates.iter().zip(first).collect();
    let mut dependencies = Vec::new();
    loop {
        let mut removed = Vec::new();
        for (candidate, decision) in pending {
            let kind = candidate.kind;
            let decision = match decision {
                Ok(Ok(checked)) if !dry_run => {
                    println!("Checking {}", candidate.path.display());
                    agree(checked, check(candidate, cutoff))
                }
                other => other,
            };
            let decision = match decision {
                Ok(Err(kept)) if !dry_run && kept.dependency.is_some() => {
                    dependencies.push((candidate, kept));
                    continue;
                }
                other => other,
            };
            reports.entry(kind).or_default().settle(
                kind.label(),
                &candidate.path,
                dry_run,
                decision,
                |path, checked| {
                    watched.extend(remove_candidate(candidate, checked, &store(path))?);
                    removed.push(path.to_owned());
                    Ok(())
                },
            );
        }
        let (ready, waiting) = dependencies
            .into_iter()
            .partition::<Vec<_>, _>(|(_, kept)| {
                let path = kept.dependency.as_ref().expect("deferred outside worktree");
                removed.iter().any(|removed| path.starts_with(removed))
            });
        dependencies = waiting;
        pending = ready
            .into_iter()
            .map(|(candidate, _)| (candidate, decide_once(check(candidate, cutoff))))
            .collect();
        if pending.is_empty() {
            break;
        }
    }
    for (candidate, kept) in dependencies {
        let kind = candidate.kind;
        reports.entry(kind).or_default().settle::<Fingerprint>(
            kind.label(),
            &candidate.path,
            dry_run,
            Ok(Err(kept)),
            |_, _| unreachable!("outside worktree still blocks removal"),
        );
    }
}

fn is_git_link(dot_git: &Path) -> bool {
    dot_git.symlink_metadata().is_ok_and(|info| info.is_file())
}

fn mount_below(root: &Path, mount: &Path) -> bool {
    mount != root && mount.starts_with(root)
}

/// Find primary checkouts in project groups, however deeply they're nested.
/// Stop at checkout roots: Git knows their worktrees, and their contents may be huge.
fn dev_repositories(dev: &Path, mounts: &BTreeSet<PathBuf>) -> Result<Vec<PathBuf>> {
    let mut repositories = Vec::new();
    let mut pending = vec![dev.to_path_buf()];
    while let Some(directory) = pending.pop() {
        let entries = match fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::NotFound
                ) =>
            {
                continue;
            }
            Err(error) => {
                return Err(error).with_context(|| format!("read {}", directory.display()));
            }
        };
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.as_encoded_bytes();
            if name.starts_with(b".")
                || matches!(name, b"node_modules" | b"target" | b"scratch")
                || !entry.file_type()?.is_dir()
            {
                continue;
            }
            let path = entry.path();
            if mounts.contains(&path) {
                continue;
            }
            match path.join(".git").symlink_metadata() {
                Ok(info) if info.is_dir() => repositories.push(path),
                // A linked worktree; its primary checkout lists it.
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    pending.push(path);
                }
                Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {}
                Err(error) => {
                    return Err(error)
                        .with_context(|| format!("inspect .git in {}", path.display()));
                }
            }
        }
    }
    Ok(repositories)
}

/// Linked worktrees of `dev`'s repositories that live under `dev`, outside ~/dev/scratch.
fn dev_worktrees(dev: &Path, mounts: &BTreeSet<PathBuf>) -> Result<BTreeMap<PathBuf, Arc<Path>>> {
    let repositories = dev_repositories(dev, mounts)?;
    let listings = tree_scan::parallel(&repositories, |repository| {
        Ok::<_, anyhow::Error>((
            Arc::<Path>::from(common_dir(repository)?),
            git_bytes(repository, &["worktree", "list", "--porcelain", "-z"])?,
        ))
    });
    let mut worktrees = BTreeMap::new();
    let scratch = dev.join("scratch");
    for (repository, listing) in repositories.iter().zip(listings) {
        let (common, listed) = match listing {
            Ok(listed) => listed,
            // A broken checkout is not ours to clean up; its worktrees stay.
            Err(error) => {
                eprintln!("Skipped repository {}: {error:#}", repository.display());
                continue;
            }
        };
        // The first record is the primary checkout itself.
        for path in listed
            .split(|&byte| byte == 0)
            .filter_map(|field| field.strip_prefix(b"worktree "))
            .skip(1)
            .map(|path| Path::new(OsStr::from_bytes(path)))
        {
            if path.starts_with(dev)
                && !path.starts_with(&scratch)
                && !path.ancestors().any(|ancestor| mounts.contains(ancestor))
                && path.canonicalize().is_ok_and(|real| real == path)
                && is_git_link(&path.join(".git"))
            {
                if path.to_str().is_none() {
                    eprintln!(
                        "Skipped worktree {}: sweep state requires UTF-8 paths",
                        path.display()
                    );
                    continue;
                }
                worktrees.insert(path.to_owned(), common.clone());
            }
        }
    }
    Ok(worktrees)
}

/// `dev` resolved, and the mount points below it; `None` without a `dev`.
fn dev_root(dev: &Path) -> Result<Option<(Arc<Path>, BTreeSet<PathBuf>)>> {
    let root = match dev.canonicalize() {
        Ok(root) => root,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("resolve {}", dev.display())),
    };
    // Btrfs subvolumes can have different device numbers without being mounts.
    let mounts = local_mounts()?
        .into_iter()
        .filter(|mount| mount_below(&root, mount))
        .collect();
    Ok(Some((root.into(), mounts)))
}

/// Primary checkouts under `dev`, which sweep never removes.
pub(crate) fn dev_checkouts(dev: &Path) -> Result<Vec<PathBuf>> {
    let Some((root, mounts)) = dev_root(dev)? else {
        return Ok(Vec::new());
    };
    let mut checkouts = dev_repositories(&root, &mounts)?;
    checkouts.sort();
    Ok(checkouts)
}

/// Linked worktrees under `dev`.
pub(crate) fn dev_candidates(dev: &Path) -> Result<Vec<Candidate>> {
    let Some((root, mounts)) = dev_root(dev)? else {
        return Ok(Vec::new());
    };
    dev_worktrees(&root, &mounts)?
        .into_iter()
        .map(|(path, common)| {
            Ok(Candidate {
                kind: Kind::Dev,
                device: fs::symlink_metadata(&path)?.dev(),
                dev: Some(DevRegistration {
                    root: root.clone(),
                    common,
                }),
                path,
            })
        })
        .collect()
}

/// Newest session update per OpenCode session directory.
pub(crate) fn session_activity(database: &Path) -> Result<Vec<(PathBuf, SystemTime)>> {
    match database.symlink_metadata() {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    }
    let output = util::command_output(
        Command::new("sqlite3")
            .args(["-readonly", "-json", "-cmd", ".timeout 3000"])
            .arg(database)
            .arg(
                "SELECT directory, MAX(time_updated) AS updated FROM session_v2 GROUP BY directory",
            ),
    )
    .with_context(|| format!("read OpenCode sessions from {}", database.display()))?;
    if output.is_empty() {
        return Ok(Vec::new());
    }
    #[derive(Deserialize)]
    struct Row {
        directory: PathBuf,
        updated: u64,
    }
    let rows: Vec<Row> = serde_json::from_slice(&output).context("invalid session result")?;
    Ok(rows
        .into_iter()
        .map(|row| {
            (
                row.directory,
                UNIX_EPOCH + std::time::Duration::from_millis(row.updated),
            )
        })
        .collect())
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_the_dedicated_scratch_root_can_be_a_mounted_parent() {
        let parent = std::path::Path::new("/home/test/dev/scratch");
        let record = "1466 166 0:100 / /home/test/dev/scratch rw shared:1 - zfs tank/scratch rw";
        assert!(super::scratch_mount(record.as_bytes(), parent));
        for other in [
            record.replace(" / ", " /subtree "),
            record.replace("tank/scratch", "tank/archive"),
            record.replace("scratch rw shared", "scratch/task rw shared"),
        ] {
            assert!(!super::scratch_mount(other.as_bytes(), parent));
        }
    }

    use super::*;
    use std::sync::Mutex;

    type TestCheck<'a> = dyn Fn(&Candidate, SystemTime) -> Result<Fingerprint> + Sync + 'a;

    thread_local! {
        /// Where a test's removals put bundles, and what they saved.
        static BUNDLES: PathBuf = std::env::temp_dir().join(format!(
            "sweep-test-bundles-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        static WATCHED: std::cell::RefCell<Vec<Watched>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    fn run(
        candidates: Vec<Candidate>,
        cutoff: SystemTime,
        check: &TestCheck<'_>,
        dry_run: bool,
        blocked: &mut Vec<Blocked>,
    ) -> Result<()> {
        let first = first_pass(&candidates, cutoff, &|_| None, check);
        let mut reports = BTreeMap::new();
        let bundles = BUNDLES.with(|dir| dir.clone());
        let index = bundles.join("saved.json");
        let mut watched = Vec::new();
        confirm(
            &candidates,
            first,
            cutoff,
            check,
            dry_run,
            &mut reports,
            &|path| Store {
                bundles: &bundles,
                note: format!("test of {}", path.display()),
                index: &index,
                checkouts: &[],
            },
            &mut watched,
        );
        WATCHED.with(|all| all.borrow_mut().extend(watched));
        let mut failures = Vec::new();
        for (kind, report) in reports {
            if let Err(error) = report.finish(kind.plural(), dry_run, blocked) {
                failures.push(format!("{error:#}"));
            }
        }
        ensure!(failures.is_empty(), "{}", failures.join("; "));
        Ok(())
    }

    fn prune_folders(
        _label: &str,
        root: &Path,
        cutoff: SystemTime,
        dry_run: bool,
        blocked: &mut Vec<Blocked>,
    ) -> Result<()> {
        let candidates = folder_candidates(Kind::TaskScratch, root, 1)?;
        run(
            candidates,
            cutoff,
            &|candidate, cutoff| inspect_tree(&candidate.path, candidate.device, cutoff, false),
            dry_run,
            blocked,
        )
    }

    fn prune_opencode(
        root: &Path,
        cutoff: SystemTime,
        database: &Path,
        dry_run: bool,
        blocked: &mut Vec<Blocked>,
    ) -> Result<()> {
        let sessions = session_activity(database)?;
        let candidates = folder_candidates(Kind::OpenCode, root, 2)?;
        let result = run(
            candidates,
            cutoff,
            &|candidate, cutoff| {
                check_worktree(
                    &candidate.path,
                    candidate.device,
                    cutoff,
                    || check_sessions(&sessions, &candidate.path, cutoff),
                    None,
                )
            },
            dry_run,
            blocked,
        );
        if !dry_run {
            tidy_opencode(root)?;
        }
        result
    }

    fn prune_dev(
        dev: &Path,
        cutoff: SystemTime,
        owner: impl Fn(&Path) -> Result<()> + Sync,
        dry_run: bool,
        blocked: &mut Vec<Blocked>,
    ) -> Result<()> {
        let candidates = dev_candidates(dev)?;
        run(
            candidates,
            cutoff,
            &|candidate, cutoff| {
                check_worktree(
                    &candidate.path,
                    candidate.device,
                    cutoff,
                    || owner(&candidate.path),
                    None,
                )
            },
            dry_run,
            blocked,
        )
    }
    use std::time::Duration;

    fn run_git(cwd: &Path, args: &[&str]) -> Result<()> {
        // Keep fixture commits from spawning detached maintenance in the
        // worktree while the test checks whether another process is using it.
        util::command_output(
            Command::new("git")
                .arg("-C")
                .arg(cwd)
                .args([
                    "-c",
                    "user.name=test",
                    "-c",
                    "user.email=test@example.invalid",
                    "-c",
                    "protocol.file.allow=always",
                    "-c",
                    "maintenance.auto=false",
                ])
                .args(args)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1"),
        )?;
        Ok(())
    }

    /// Age a whole tree, as an untouched worktree would be.
    fn age(path: &Path, time: SystemTime) -> Result<()> {
        let info = fs::symlink_metadata(path)?;
        if info.is_symlink() {
            let seconds = time.duration_since(SystemTime::UNIX_EPOCH)?.as_secs();
            util::command_output(
                Command::new("touch")
                    .args(["-h", "-m", "-d", &format!("@{seconds}"), "--"])
                    .arg(path),
            )?;
            return Ok(());
        }
        if info.is_dir() {
            for entry in fs::read_dir(path)? {
                age(&entry?.path(), time)?;
            }
        }
        fs::File::open(path)?.set_modified(time)?;
        Ok(())
    }

    /// A pushed repository: `remote.git` and its clone `checkout`.
    fn repository(base: &Path) -> Result<(PathBuf, PathBuf)> {
        let remote = base.join("remote.git");
        let checkout = base.join("checkout");
        run_git(
            base,
            &["init", "--quiet", "--bare", "-b", "main", "remote.git"],
        )?;
        run_git(
            base,
            &["clone", "--quiet", remote.to_str().unwrap(), "checkout"],
        )?;
        run_git(
            &checkout,
            &["commit", "--quiet", "--allow-empty", "-m", "init"],
        )?;
        run_git(&checkout, &["push", "--quiet", "origin", "main"])?;
        Ok((remote, checkout))
    }

    fn add_worktree(checkout: &Path, path: &Path, branch: Option<&str>) -> Result<()> {
        let path = path.to_str().unwrap();
        match branch {
            Some(branch) => run_git(
                checkout,
                &["worktree", "add", "--quiet", "-b", branch, path, "main"],
            ),
            None => run_git(
                checkout,
                &["worktree", "add", "--quiet", "--detach", path, "main"],
            ),
        }
    }

    #[test]
    fn parent_reads_the_parent_pid_after_the_command_name() {
        assert_eq!(
            parent(Path::new("/proc/self")),
            Some(std::os::unix::process::parent_id())
        );
        assert_eq!(parent(Path::new("/proc/not-a-process")), None);
    }

    #[test]
    fn missing_loose_commits_block_packed_ref_repair() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let (_, checkout) = repository(&temp.path().canonicalize()?)?;
        run_git(&checkout, &["pack-refs", "--all"])?;
        run_git(
            &checkout,
            &["commit", "-qm", "unpublished", "--allow-empty"],
        )?;
        let refs = checkout.join(".git/refs");
        fs::remove_dir_all(&refs)?;
        let error = repair_packed_refs(temp.path(), &checkout).unwrap_err();
        assert!(
            error.to_string().contains("unreachable commit"),
            "{error:#}"
        );
        assert!(!refs.exists());
        Ok(())
    }

    #[test]
    fn repair_rechecks_processes_after_the_shared_scan() -> Result<()> {
        let _remembering = tree_scan::remember();
        preload()?;
        let temp = tempfile::tempdir()?;
        let base = temp.path().canonicalize()?;
        let (_, checkout) = repository(&base)?;
        run_git(&checkout, &["pack-refs", "--all"])?;
        let refs = checkout.join(".git/refs");
        fs::remove_dir_all(&refs)?;
        let mut process = Command::new("cat")
            .stdin(std::process::Stdio::piped())
            .current_dir(&base)
            .spawn()?;
        let result = repair_packed_refs(&base, &checkout);
        process.wait()?;
        let error = result.unwrap_err();
        assert!(error.to_string().contains("working directory"), "{error:#}");
        assert!(!refs.exists());
        Ok(())
    }

    #[test]
    fn multi_repo_workspace_saves_and_unregisters_each_nested_worktree() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let base = fs::canonicalize(temp.path())?;
        let (a, b) = (base.join("a"), base.join("b"));
        fs::create_dir_all(&a)?;
        fs::create_dir_all(&b)?;
        let (_, repo_a) = repository(&a)?;
        let (_, repo_b) = repository(&b)?;
        // Like .t3/worktrees/<project>/<id>: no Git on top, one linked
        // worktree per repository inside.
        let root = base.join("worktrees");
        let idle = root.join("dev/idle");
        let busy = root.join("dev/busy");
        add_worktree(&repo_a, &idle.join("a"), Some("feat-a"))?;
        run_git(
            &idle.join("a"),
            &["commit", "--quiet", "--allow-empty", "-m", "unpushed"],
        )?;
        add_worktree(&repo_b, &idle.join("b"), None)?;
        fs::write(idle.join("b/wip.txt"), "wip")?;
        add_worktree(&repo_a, &busy.join("a"), None)?;
        add_worktree(&repo_b, &busy.join("b"), Some("busy-b"))?;
        let now = SystemTime::now();
        let old = now - Duration::from_secs(10 * 86_400);
        for path in [&root, &repo_a.join(".git"), &repo_b.join(".git")] {
            age(path, old)?;
        }
        // A commit in one nested worktree keeps its idle sibling too.
        run_git(
            &busy.join("b"),
            &["commit", "--quiet", "--allow-empty", "-m", "recent"],
        )?;
        age(&busy, old)?;
        let cutoff = now - Duration::from_secs(2 * 86_400);
        let candidates = folder_candidates(Kind::T3Worktree, &root, 2)?;
        assert_eq!(candidates.len(), 2);
        let mut blocked = Vec::new();
        run(
            candidates,
            cutoff,
            &|candidate, cutoff| {
                check_worktree(&candidate.path, candidate.device, cutoff, || Ok(()), None)
            },
            false,
            &mut blocked,
        )?;
        assert!(blocked.is_empty(), "{blocked:#?}");
        assert!(!idle.exists() && busy.exists());
        let wip = |repo: &Path| {
            git(
                repo,
                &[
                    "for-each-ref",
                    "--format=%(refname:short)",
                    "refs/heads/sweep/wip/",
                ],
            )
        };
        for (repo, name) in [(&repo_a, "a"), (&repo_b, "b")] {
            // Each idle registration went with the folder; the busy ones stayed.
            let listed = git(repo, &["worktree", "list", "--porcelain"])?;
            assert!(
                !listed.contains(idle.to_str().unwrap())
                    && listed.contains(busy.join(name).to_str().unwrap()),
                "{listed}"
            );
        }
        // A branch already holds the unpushed commit, so nothing more is saved;
        // the uncommitted file became a WIP branch.
        assert_eq!(wip(&repo_a)?, "");
        let saved = wip(&repo_b)?;
        assert_eq!(git(&repo_b, &["show", &format!("{saved}:wip.txt")])?, "wip");
        let _ = fs::remove_dir_all(BUNDLES.with(|dir| dir.clone()));
        Ok(())
    }

    #[test]
    fn git_status_refreshing_the_index_is_not_activity() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let base = temp.path().canonicalize()?;
        let (_remote, checkout) = repository(&base)?;
        let worktree = base.join("linked");
        add_worktree(&checkout, &worktree, Some("linked"))?;
        let admin = admin_dir(&worktree)?;
        let old = SystemTime::now() - Duration::from_secs(10 * 86_400);
        age(&admin, old)?;
        // A Git UI's `git status` rewrites only the index.
        fs::File::open(admin.join("index"))?.set_modified(SystemTime::now())?;
        assert_eq!(git_activity(&worktree).map(|(time, _)| time), Some(old));
        Ok(())
    }

    #[test]
    fn vanished_t3_checkout_with_local_history_or_staged_changes_still_blocks() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let base = temp.path().canonicalize()?;
        let (_remote, checkout) = repository(&base)?;
        let root = base.join(T3_WORKTREES);
        let worktrees = root.join("main");
        let missing = worktrees.join("vanished/.scratch/parts/bevy");
        fs::create_dir_all(missing.parent().unwrap())?;
        add_worktree(&checkout, &missing, Some("vanished"))?;
        let admin = admin_dir(&missing)?;
        let common = common_dir(&checkout)?;
        fs::remove_dir_all(&missing)?;
        let registration = StaleWorktree {
            checkout: missing.clone(),
            admin: admin.clone(),
        };
        assert_eq!(
            verify_worktree_list(&common, &[&missing], Some(&root))?,
            BTreeSet::from([StaleWorktree {
                checkout: missing.clone(),
                admin: admin.clone()
            }])
        );
        assert!(verify_worktree_list(&common, &[&missing], Some(&root.join("wrong"))).is_err());
        fs::write(admin.join("locked"), "manual lock")?;
        assert!(RemovalLock::acquire_stale(&registration, &root).is_err());
        assert_eq!(fs::read_to_string(admin.join("locked"))?, "manual lock");
        fs::remove_file(admin.join("locked"))?;
        let lock = RemovalLock::acquire_stale(&registration, &root)?;
        assert!(verify_worktree_list(&common, &[&missing], Some(&root)).is_err());
        lock.verify_still_stale()?;
        fs::create_dir(&missing)?;
        assert!(lock.verify_still_stale().is_err());
        fs::remove_dir(&missing)?;
        drop(lock);
        assert!(!admin.join("locked").exists());
        run_git(&checkout, &["worktree", "prune", "--expire", "now"])?;

        let local = worktrees.join("local");
        add_worktree(&checkout, &local, Some("local"))?;
        run_git(&local, &["commit", "--allow-empty", "-m", "private"])?;
        run_git(&local, &["reset", "--hard", "main"])?;
        fs::remove_dir_all(&local)?;
        assert!(verify_worktree_list(&common, &[&local], Some(&root)).is_err());
        run_git(&checkout, &["worktree", "prune", "--expire", "now"])?;

        let staged = worktrees.join("staged");
        add_worktree(&checkout, &staged, Some("staged"))?;
        fs::write(staged.join("new.txt"), "staged work")?;
        run_git(&staged, &["add", "new.txt"])?;
        fs::remove_dir_all(&staged)?;
        assert!(verify_worktree_list(&common, &[&staged], Some(&root)).is_err());
        Ok(())
    }

    #[test]
    fn vanished_t3_checkout_with_conflict_recovery_blobs_still_blocks() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let base = temp.path().canonicalize()?;
        let (_remote, checkout) = repository(&base)?;
        let root = base.join(T3_WORKTREES);
        let linked = root.join("main/conflict");
        fs::create_dir_all(linked.parent().unwrap())?;
        add_worktree(&checkout, &linked, Some("conflict"))?;

        let file = linked.join("file");
        fs::write(&file, "original")?;
        run_git(&linked, &["add", "file"])?;
        run_git(&linked, &["commit", "-m", "add file"])?;
        let original = git(&linked, &["rev-parse", "HEAD:file"])?;
        fs::write(&file, "conflict content")?;
        let conflict = git(&linked, &["hash-object", "-w", "file"])?;
        let stages = base.join("conflict-stages");
        fs::write(
            &stages,
            format!(
                "0 {}\tfile\n100644 {original} 2\tfile\n100644 {conflict} 3\tfile\n",
                "0".repeat(original.len())
            ),
        )?;
        util::command_output(
            salvage::command(&linked)
                .args(["update-index", "--index-info"])
                .stdin(fs::File::open(stages)?),
        )?;
        fs::write(file, "original")?;
        run_git(&linked, &["add", "file"])?;
        run_git(&linked, &["diff-index", "--cached", "--quiet", "HEAD"])?;
        assert!(!git_bytes(&linked, &["ls-files", "--resolve-undo"])?.is_empty());
        fs::remove_dir_all(&linked)?;

        let common = common_dir(&checkout)?;
        assert!(verify_worktree_list(&common, &[&linked], Some(&root)).is_err());
        Ok(())
    }

    #[test]
    fn swiftpm_pin_only_replaces_an_empty_object_store_with_matching_files() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let base = temp.path().canonicalize()?;
        let (remote, checkout) = repository(&base)?;
        fs::write(checkout.join("file.txt"), "from the mirror\n")?;
        run_git(&checkout, &["add", "file.txt"])?;
        run_git(&checkout, &["commit", "-m", "add file"])?;
        run_git(&checkout, &["push", "origin", "main"])?;

        let url = remote.to_str().context("test origin path")?;
        let workspace = base.join("workspace");
        let build = workspace.join(".build");
        let checkouts = build.join("checkouts");
        let repositories = build.join("repositories");
        let cache = base.join("cache");
        for directory in [&checkouts, &repositories, &cache] {
            fs::create_dir_all(directory)?;
        }
        for directory in [&repositories, &cache] {
            run_git(directory, &["clone", "--mirror", url, "dependency-id"])?;
        }
        let external = cache.join("dependency-id");
        run_git(&external, &["repack", "-ad"])?;
        let mirror = repositories.join("dependency-id");
        run_git(
            &checkouts,
            &["clone", "--shared", mirror.to_str().unwrap(), "dependency"],
        )?;
        let dependency = checkouts.join("dependency");
        run_git(&dependency, &["checkout", "--detach"])?;
        run_git(&dependency, &["branch", "private"])?;
        let head = git(&dependency, &["rev-parse", "HEAD"])?;
        fs::write(
            build.join("workspace-state.json"),
            serde_json::to_vec(&serde_json::json!({
                "object": {"dependencies": [{
                    "packageRef": {"kind": "remoteSourceControl", "location": url},
                    "state": {"name": "sourceControlCheckout", "checkoutState": {"revision": head}},
                    "subpath": "dependency"
                }]}
            }))?,
        )?;
        // Even when Git considers the tracked file clean, sweep must compare
        // its bytes with the pinned tree before discarding the checkout.
        run_git(
            &dependency,
            &["update-index", "--skip-worktree", "file.txt"],
        )?;
        fs::remove_dir_all(&mirror)?;
        assert!(reproducible_swiftpm(&workspace, &dependency, &cache)?.is_none());
        fs::remove_file(dependency.join(".git/refs/heads/private"))?;
        assert_eq!(
            reproducible_swiftpm(&workspace, &dependency, &cache)?,
            Some(cache.join("dependency-id/objects"))
        );

        let hook = dependency.join(".git/hooks/pre-commit");
        fs::write(&hook, "custom hook\n")?;
        assert!(reproducible_swiftpm(&workspace, &dependency, &cache)?.is_none());
        fs::remove_file(hook)?;

        run_git(&dependency, &["config", "remote.backup.url", url])?;
        assert!(reproducible_swiftpm(&workspace, &dependency, &cache)?.is_none());
        run_git(
            &dependency,
            &["config", "--remove-section", "remote.backup"],
        )?;

        let pack = external.join("objects/pack");
        let local_pack = workspace.join("pack");
        fs::rename(&pack, &local_pack)?;
        std::os::unix::fs::symlink(&local_pack, &pack)?;
        assert!(reproducible_swiftpm(&workspace, &dependency, &cache)?.is_none());
        fs::remove_file(&pack)?;
        fs::rename(local_pack, pack)?;

        fs::write(dependency.join("file.txt"), "hidden local edit\n")?;
        assert!(reproducible_swiftpm(&workspace, &dependency, &cache)?.is_none());
        Ok(())
    }

    #[test]
    fn removal_keeps_worktrees_changed_or_locked_after_their_check() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let base = fs::canonicalize(temp.path())?;
        let (_remote, checkout) = repository(&base)?;
        let worktree = base.join("worktree");
        add_worktree(&checkout, &worktree, None)?;
        let admin = admin_dir(&worktree)?;
        let device = worktree.metadata()?.dev();
        let check = || {
            check_worktree(
                &worktree,
                device,
                SystemTime::now() + Duration::from_secs(60),
                || Ok(()),
                None,
            )
        };
        let store = Store {
            bundles: &base.join("bundles"),
            note: String::new(),
            index: &base.join("saved.json"),
            checkouts: &[],
        };

        let checked = check()?;
        assert!(checked.saves.is_empty());
        fs::write(worktree.join("late.txt"), "")?;
        let error = remove(&worktree, checked, &store, None).unwrap_err();
        assert!(error.to_string().contains("changed while sweep saved it"));
        assert!(worktree.join("late.txt").exists() && !admin.join("locked").exists());
        fs::remove_file(worktree.join("late.txt"))?;

        let checked = check()?;
        run_git(&checkout, &["worktree", "lock", worktree.to_str().unwrap()])?;
        let error = remove(&worktree, checked, &store, None).unwrap_err();
        assert!(error.to_string().contains("lock worktree"));
        assert!(worktree.exists() && admin.join("locked").exists());
        run_git(
            &checkout,
            &["worktree", "unlock", worktree.to_str().unwrap()],
        )?;

        remove(&worktree, check()?, &store, None)?;
        assert!(!worktree.exists() && !admin.exists());
        assert_eq!(
            git(&checkout, &["worktree", "list", "--porcelain"])?
                .lines()
                .filter(|line| line.starts_with("worktree "))
                .count(),
            1
        );
        Ok(())
    }

    #[test]
    fn prune_removes_only_safe_idle_worktrees() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let base = fs::canonicalize(temp.path())?;
        let (remote, checkout) = repository(&base)?;
        fs::write(checkout.join(".git/info/exclude"), "/src/.scratch/\n")?;
        let root = base.join("worktrees");
        let project = root.join("abc123");
        fs::create_dir_all(&project)?;
        let add = |name: &str, branch: Option<&str>| -> Result<PathBuf> {
            let path = project.join(name);
            add_worktree(&checkout, &path, branch)?;
            Ok(path)
        };
        let landed = add("landed", None)?;
        // A local branch keeps unpushed commits after its worktree goes.
        let branched = add("branched", Some("feature"))?;
        run_git(
            &branched,
            &["commit", "--quiet", "--allow-empty", "-m", "local"],
        )?;
        let dirty = add("dirty", None)?;
        fs::write(dirty.join("wip.txt"), "wip")?;
        let detached = add("detached", None)?;
        run_git(
            &detached,
            &["commit", "--quiet", "--allow-empty", "-m", "orphan"],
        )?;
        let busy = add("busy", None)?;
        let busy_scratch = busy.join(".scratch");
        fs::create_dir(&busy_scratch)?;
        let locked = add("locked", None)?;
        run_git(&checkout, &["worktree", "lock", locked.to_str().unwrap()])?;
        // Committed nested worktrees and pushed clones go with their parent.
        let nesting = add("nesting", None)?;
        let nested = nesting.join("src/.scratch/worktrees/inner");
        add_worktree(&checkout, &nested, Some("inner"))?;
        run_git(
            &nested,
            &["commit", "--quiet", "--allow-empty", "-m", "nested"],
        )?;
        let pushed_clone = nesting.join("src/.scratch/clone");
        run_git(
            &base,
            &[
                "clone",
                "--quiet",
                remote.to_str().unwrap(),
                pushed_clone.to_str().unwrap(),
            ],
        )?;
        // Unsaved work, nested or not, is saved before its workspace goes.
        let nested_dirty = add("nested-dirty", None)?;
        let inner_dirty = nested_dirty.join("src/.scratch/worktrees/inner");
        add_worktree(&checkout, &inner_dirty, None)?;
        fs::write(inner_dirty.join("wip.txt"), "wip")?;
        let unpushed = add("unpushed", None)?;
        let clone = unpushed.join("src/.scratch/clone");
        run_git(
            &base,
            &[
                "clone",
                "--quiet",
                remote.to_str().unwrap(),
                clone.to_str().unwrap(),
            ],
        )?;
        run_git(
            &clone,
            &["commit", "--quiet", "--allow-empty", "-m", "local"],
        )?;
        let broken = add("broken", None)?;
        fs::create_dir_all(broken.join("src/.scratch/clone/.git"))?;

        let now = SystemTime::now();
        let max_age = Duration::from_secs(8 * 86_400);
        age(&project, now - 2 * max_age)?;
        // Git's administrative files for the worktrees count as activity too.
        age(&checkout.join(".git/worktrees"), now - 2 * max_age)?;
        let recent = add("recent", None)?;
        let mut process = Command::new("sleep")
            .arg("30")
            .current_dir(&busy_scratch)
            .spawn()?;

        let database = base.join("missing.db");
        let mut blocked = Vec::new();
        let result = (|| -> Result<()> {
            prune_opencode(&root, now - max_age, &database, true, &mut Vec::new())?;
            assert!(landed.exists() && branched.exists() && nesting.exists());
            prune_opencode(&root, now - max_age, &database, false, &mut blocked)?;
            Ok(())
        })();
        process.kill()?;
        process.wait()?;
        result?;
        // Only what cannot be saved asks for attention.
        let needs: Vec<_> = blocked.iter().map(|entry| entry.path.clone()).collect();
        assert_eq!(needs, vec![broken.clone()], "{blocked:#?}");
        for gone in [
            &landed,
            &branched,
            &nesting,
            &dirty,
            &detached,
            &nested_dirty,
            &unpushed,
        ] {
            assert!(!gone.exists(), "{} was kept", gone.display());
        }
        for kept in [&busy, &locked, &broken, &recent] {
            assert!(kept.exists(), "{} was removed", kept.display());
        }
        run_git(&checkout, &["rev-parse", "--verify", "feature"])?;
        run_git(&checkout, &["rev-parse", "--verify", "inner"])?;
        // The nested worktree's entry is pruned, so its branch is free again.
        add_worktree(&checkout, &base.join("again"), None)?;
        run_git(&base.join("again"), &["switch", "--quiet", "inner"])?;
        // Uncommitted files and a detached commit became local WIP branches.
        let wip = git(
            &checkout,
            &[
                "for-each-ref",
                "--format=%(refname:short)",
                "refs/heads/sweep/wip/",
            ],
        )?;
        let wip: Vec<_> = wip.lines().collect();
        assert_eq!(wip.len(), 3, "{wip:?}");
        let saved_dirty = wip
            .iter()
            .find(|branch| branch.ends_with("-dirty"))
            .context("no WIP branch for the dirty worktree")?;
        assert_eq!(
            git(&checkout, &["show", &format!("{saved_dirty}:wip.txt")])?,
            "wip"
        );
        assert!(wip.iter().any(|branch| branch.ends_with("-detached")));
        assert!(
            wip.iter()
                .any(|branch| branch.ends_with("-nested-dirty-inner"))
        );
        // The unpushed clone left a bundle with its commit.
        let saved: Vec<salvage::Saved> =
            util::load_json(&BUNDLES.with(|dir| dir.join("saved.json")))?;
        let bundle = saved
            .iter()
            .find_map(|saved| match &saved.place {
                salvage::Place::Bundle { file, .. } => Some(file.clone()),
                _ => None,
            })
            .context("no bundle for the unpushed clone")?;
        let heads = util::output("git", &["bundle", "list-heads", bundle.to_str().unwrap()])?;
        assert!(heads.contains("refs/heads/main"), "{heads}");
        let restored = base.join("restored");
        run_git(
            &base,
            &[
                "clone",
                "--quiet",
                bundle.to_str().unwrap(),
                restored.to_str().unwrap(),
            ],
        )?;
        assert_eq!(git(&restored, &["log", "-1", "--format=%s"])?, "local");
        // Removing a worktree on a branch watches that branch for deletion.
        let watched = WATCHED.with(|all| std::mem::take(&mut *all.borrow_mut()));
        assert!(watched.iter().any(|entry| entry.branch == "feature"));
        let _ = fs::remove_dir_all(BUNDLES.with(|dir| dir.clone()));
        Ok(())
    }

    #[test]
    fn linked_worktree_discards_only_its_root_scratch() -> Result<()> {
        discards_only_root_scratch(false)
    }

    /// A global `.scratch/` ignore rule makes `git add` fail on any pathspec
    /// that names it, even an exclude.
    #[test]
    fn linked_worktree_discards_its_ignored_root_scratch() -> Result<()> {
        discards_only_root_scratch(true)
    }

    fn discards_only_root_scratch(ignored: bool) -> Result<()> {
        let temp = tempfile::tempdir()?;
        let base = fs::canonicalize(temp.path())?;
        let (remote, checkout) = repository(&base)?;
        run_git(&checkout, &["config", "core.excludesFile", "/dev/null"])?;
        if ignored {
            fs::write(checkout.join(".git/info/exclude"), ".scratch/\n")?;
        }
        let worktree = base.join("worktree");
        add_worktree(&checkout, &worktree, None)?;
        let scratch = worktree.join(".scratch");
        fs::create_dir(&scratch)?;
        // A bare mirror and a dirty reference clone are both recoverable
        // repositories, even when their working files are disposable.
        run_git(
            &scratch,
            &[
                "clone",
                "--mirror",
                "--quiet",
                remote.to_str().unwrap(),
                "mirror",
            ],
        )?;
        fs::write(
            scratch.join("mirror/CACHEDIR.TAG"),
            "Signature: 8a477f597d28d172789f06886806bc55\n",
        )?;
        run_git(
            &scratch,
            &["clone", "--quiet", remote.to_str().unwrap(), "reference"],
        )?;
        let reference = scratch.join("reference");
        run_git(
            &reference,
            &["commit", "--quiet", "--allow-empty", "-m", "unpushed"],
        )?;
        fs::write(reference.join("wip.txt"), "throw away")?;
        let tracked = scratch.join("tracked.txt");
        fs::write(&tracked, "committed")?;
        run_git(&worktree, &["add", "--force", ".scratch/tracked.txt"])?;
        run_git(&worktree, &["commit", "--quiet", "-m", "track fixture"])?;
        run_git(&worktree, &["branch", "kept"])?;
        fs::write(&tracked, "throw away this too")?;

        let now = SystemTime::now();
        let day = Duration::from_secs(86_400);
        let old = now - 2 * day;
        let cutoff = now - day;
        let device = worktree.metadata()?.dev();
        let check = || check_worktree(&worktree, device, cutoff, || Ok(()), None);
        age(&worktree, old)?;
        age(&checkout.join(".git/worktrees"), old)?;
        fs::create_dir(scratch.join("recent"))?;
        let kept = decide_once(check())?.expect_err("recent scratch did not keep the worktree");
        assert!(kept.reason.contains("changed recently"), "{kept:?}");
        age(&scratch, old)?;
        fs::write(&tracked, "recent scratch edit")?;
        let kept =
            decide_once(check())?.expect_err("recent scratch edit did not keep the worktree");
        assert!(
            kept.reason.contains("tracked.txt changed recently"),
            "{kept:?}"
        );
        age(&scratch, old)?;
        fs::write(reference.join("wip.txt"), "recent clone edit")?;
        let kept = decide_once(check())?.expect_err("recent clone edit did not keep the worktree");
        assert!(
            kept.reason.contains("reference/wip.txt changed recently"),
            "{kept:?}"
        );
        age(&scratch, old)?;
        let checked = check()?;
        assert_eq!(
            checked.saves,
            [
                Save::Repository {
                    repo: scratch.join("mirror"),
                },
                Save::Repository {
                    repo: reference.join(".git"),
                },
            ]
        );

        // Only the root `.scratch/` is disposable, and a saved WIP commit
        // must not pick up its uncommitted changes along with real work.
        let work = worktree.join("code/.scratch");
        fs::create_dir_all(&work)?;
        fs::write(work.join("wip.txt"), "save me")?;
        fs::write(worktree.join("code/notes.txt"), "save me too")?;
        age(&worktree, old)?;
        let checked = check()?;
        let store = Store {
            bundles: &base.join("bundles"),
            note: String::new(),
            index: &base.join("saved.json"),
            checkouts: &[],
        };
        remove(&worktree, checked, &store, None)?;
        assert!(!worktree.exists());
        let entries: Vec<salvage::Saved> = util::load_json(store.index)?;
        assert_eq!(entries.len(), 3);
        let commit = entries
            .iter()
            .find_map(|saved| match &saved.place {
                salvage::Place::Branch { commit, .. } => Some(commit),
                _ => None,
            })
            .context("missing outer WIP branch")?;
        let saved_file = |path| git(&checkout, &["show", &format!("{commit}:{path}")]);
        assert_eq!(saved_file("code/notes.txt")?, "save me too");
        // A global `.scratch/` rule ignores nested ones too, like any ignored file.
        assert_eq!(
            saved_file("code/.scratch/wip.txt").ok(),
            (!ignored).then(|| "save me".into())
        );
        assert_eq!(saved_file(".scratch/tracked.txt")?, "committed");
        assert!(saved_file(".scratch/reference").is_err());
        assert_eq!(fs::read_dir(store.bundles)?.count(), 2);
        Ok(())
    }

    #[test]
    fn cargo_downloads_need_no_history_but_local_commits_do() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let base = fs::canonicalize(temp.path())?;
        let (_, source) = repository(&base)?;
        run_git(
            &source,
            &["commit", "--quiet", "--allow-empty", "-m", "dependency"],
        )?;
        let head = git(&source, &["rev-parse", "HEAD"])?;
        let parent = git(&source, &["rev-parse", "HEAD^"])?;
        let workspace = base.join("workspace");
        let cache = workspace.join("cargo-home/git");
        let checkout = cache
            .join("checkouts/dep-0123456789abcdef")
            .join(&head[..7]);
        fs::create_dir_all(checkout.parent().unwrap())?;
        fs::write(
            cache.join("CACHEDIR.TAG"),
            "Signature: 8a477f597d28d172789f06886806bc55\n",
        )?;
        run_git(
            &base,
            &[
                "clone",
                "--quiet",
                "--no-hardlinks",
                source.to_str().unwrap(),
                checkout.to_str().unwrap(),
            ],
        )?;
        run_git(&checkout, &["remote", "remove", "origin"])?;
        fs::write(checkout.join(".cargo-ok"), "")?;
        let now = SystemTime::now();
        let day = Duration::from_secs(86_400);
        let device = workspace.metadata()?.dev();
        let check = || -> Result<Fingerprint> {
            age(&workspace, now - 2 * day)?;
            inspect_tree(&workspace, device, now - day, false)
        };
        let (dir, file) = parent.split_at(2);
        fs::remove_file(checkout.join(".git/objects").join(dir).join(file))?;
        assert!(git(&checkout, &["rev-list", "HEAD"]).is_err());
        assert_eq!(check()?.saves, []);

        run_git(&checkout, &["config", "user.name", "Test"])?;
        run_git(&checkout, &["config", "user.email", "test@example.com"])?;
        // A branch on anything else is local work, whose history must hold up.
        run_git(&checkout, &["branch", "local"])?;
        assert_eq!(check()?.saves, []);
        let tree = git(&checkout, &["rev-parse", "HEAD^{tree}"])?;
        let commit = git(
            &checkout,
            &["commit-tree", &tree, "-p", "HEAD", "-m", "local"],
        )?;
        run_git(&checkout, &["update-ref", "refs/heads/local", &commit])?;
        let blocked = decide_once(check())?.expect_err("lost a local commit");
        assert!(
            blocked.reason.contains("cannot inspect nested"),
            "{blocked:?}"
        );
        Ok(())
    }

    #[test]
    fn root_scratch_repositories_cannot_lose_worktrees_outside_the_workspace() -> Result<()> {
        // Snapshot processes before Git sets up the fixture. A concurrent test
        // can fork while Git has a fixture descriptor open.
        let _remembering = tree_scan::remember();
        preload()?;
        let temp = tempfile::tempdir()?;
        let base = fs::canonicalize(temp.path())?;
        let (remote, checkout) = repository(&base)?;
        let old = SystemTime::now() - Duration::from_secs(2 * 86_400);
        for (kind, mode) in [("mirror", "--mirror"), ("clone", "--no-hardlinks")] {
            let worktree = base.join(kind);
            add_worktree(&checkout, &worktree, None)?;
            let scratch = worktree.join(".scratch/.build");
            fs::create_dir_all(&scratch)?;
            run_git(
                &scratch,
                &["clone", mode, "--quiet", remote.to_str().unwrap(), "repo"],
            )?;
            let outside = base.join(format!("outside\n{kind}"));
            add_worktree(&scratch.join("repo"), &outside, None)?;
            age(&worktree, old)?;
            let kept = decide_once(inspect_tree(
                &worktree,
                worktree.metadata()?.dev(),
                old + Duration::from_secs(86_400),
                true,
            ))?
            .expect_err("Git metadata shared with an outside checkout must stay");
            assert!(
                kept.blocker && kept.reason.contains("has a worktree outside"),
                "{kept:?}"
            );
            assert!(kept.reason.contains(outside.to_str().unwrap()));
        }
        Ok(())
    }

    #[test]
    fn root_scratch_submodules_can_be_removed_unless_they_own_an_outside_worktree() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let base = fs::canonicalize(temp.path())?;
        let (remote, checkout) = repository(&base)?;
        run_git(&checkout, &["config", "core.excludesFile", "/dev/null"])?;
        let worktree = base.join("worktree");
        add_worktree(&checkout, &worktree, Some("topic"))?;
        run_git(
            &worktree,
            &[
                "submodule",
                "add",
                "--quiet",
                remote.to_str().unwrap(),
                ".scratch/module",
            ],
        )?;
        run_git(&worktree, &["commit", "--quiet", "-m", "track submodule"])?;
        assert!(changes(&worktree)?.is_empty());
        let old = SystemTime::now() - Duration::from_secs(2 * 86_400);
        age(&worktree, old)?;
        age(&checkout.join(".git/worktrees"), old)?;
        let device = worktree.metadata()?.dev();
        let cutoff = old + Duration::from_secs(86_400);
        let check = || check_worktree(&worktree, device, cutoff, || Ok(()), None);
        let module = worktree.join(".scratch/module");
        let repo = admin_dir(&module)?;
        assert!(
            check()?
                .saves
                .contains(&Save::Repository { repo: repo.clone() })
        );
        run_git(&module, &["checkout", "--detach"])?;
        fs::write(module.join("checkpoint.txt"), "preserve this checkpoint\n")?;
        run_git(&module, &["add", "checkpoint.txt"])?;
        run_git(&module, &["commit", "--quiet", "-m", "preserve module"])?;
        let head = git(&module, &["rev-parse", "HEAD"])?;
        let outside = base.join("outside");
        add_worktree(&module, &outside, None)?;
        age(&worktree, old)?;
        age(&checkout.join(".git/worktrees"), old)?;
        let kept = decide_once(check())?.expect_err("the module owns an outside worktree");
        assert!(
            kept.blocker && kept.reason.contains("has a worktree outside"),
            "{kept:?}"
        );

        // Removing the gitlink leaves the module repository in the admin directory.
        run_git(&worktree, &["rm", "--quiet", "--force", ".scratch/module"])?;
        run_git(&worktree, &["commit", "--quiet", "-m", "remove submodule"])?;
        age(&worktree, old)?;
        age(&checkout.join(".git/worktrees"), old)?;
        let kept = decide_once(check())?.expect_err("the retired module still owns a worktree");
        assert!(
            kept.blocker && kept.reason.contains("has a worktree outside"),
            "{kept:?}"
        );
        util::command_output(
            salvage::command(&worktree)
                .arg("--git-dir")
                .arg(&repo)
                .arg("--work-tree")
                .arg(&worktree)
                .args(["worktree", "remove"])
                .arg(&outside),
        )?;
        let checked = check()?;
        assert!(
            checked
                .saves
                .contains(&Save::Repository { repo: repo.clone() })
        );
        let store = Store {
            bundles: &base.join("bundles"),
            note: String::new(),
            index: &base.join("saved.json"),
            checkouts: &[],
        };
        remove(&worktree, checked, &store, None)?;
        assert!(!worktree.exists());
        assert!(!repo.exists());
        let entries: Vec<salvage::Saved> = util::load_json(store.index)?;
        let [saved] = entries.try_into().expect("expected one bundle");
        let salvage::Place::Bundle { file, .. } = saved.place else {
            panic!("expected a bundle");
        };
        let restored = base.join("restored.git");
        run_git(
            &base,
            &[
                "clone",
                "--mirror",
                file.to_str().unwrap(),
                restored.to_str().unwrap(),
            ],
        )?;
        git(
            &restored,
            &["cat-file", "-e", &format!("{head}:checkpoint.txt")],
        )?;
        Ok(())
    }

    #[test]
    fn saves_a_checkout_with_separate_git_metadata_in_a_cache() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let base = fs::canonicalize(temp.path())?;
        let workspace = base.join("workspace");
        let repo = workspace.join("target/checkpoint.git");
        let checkout = workspace.join("checkout");
        fs::create_dir_all(repo.parent().unwrap())?;
        run_git(
            &base,
            &[
                "init",
                "--quiet",
                "--separate-git-dir",
                repo.to_str().unwrap(),
                checkout.to_str().unwrap(),
            ],
        )?;
        fs::write(
            checkout.join("checkpoint.txt"),
            "preserve this checkpoint\n",
        )?;
        run_git(&checkout, &["add", "checkpoint.txt"])?;
        run_git(
            &checkout,
            &["commit", "--quiet", "-m", "preserve checkpoint"],
        )?;
        let old = SystemTime::now() - Duration::from_secs(2 * 86_400);
        age(&workspace, old)?;
        let checked = inspect_tree(
            &workspace,
            workspace.metadata()?.dev(),
            old + Duration::from_secs(86_400),
            false,
        )?;
        let store = Store {
            bundles: &base.join("bundles"),
            note: String::new(),
            index: &base.join("saved.json"),
            checkouts: &[],
        };
        remove_folder(&workspace, checked, &store)?;
        assert!(!workspace.exists());
        let entries: Vec<salvage::Saved> = util::load_json(store.index)?;
        assert!(matches!(
            entries.as_slice(),
            [salvage::Saved {
                place: salvage::Place::Bundle { .. },
                ..
            }]
        ));
        Ok(())
    }

    #[test]
    fn keeps_separate_git_metadata_for_an_outside_primary_checkout() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let base = fs::canonicalize(temp.path())?;
        let workspace = base.join("workspace");
        let repo = workspace.join("target/checkpoint.git");
        let primary = base.join("primary");
        fs::create_dir_all(repo.parent().unwrap())?;
        run_git(
            &base,
            &[
                "init",
                "--quiet",
                "--initial-branch=main",
                "--separate-git-dir",
                repo.to_str().unwrap(),
                primary.to_str().unwrap(),
            ],
        )?;
        run_git(
            &primary,
            &["commit", "--quiet", "--allow-empty", "-m", "root"],
        )?;
        add_worktree(&primary, &workspace.join("linked"), None)?;
        let old = SystemTime::now() - Duration::from_secs(2 * 86_400);
        age(&workspace, old)?;
        let kept = decide_once(inspect_tree(
            &workspace,
            workspace.metadata()?.dev(),
            old + Duration::from_secs(86_400),
            false,
        ))?
        .expect_err("the primary checkout is outside the workspace");
        assert!(kept.blocker && kept.reason.contains("cannot identify the Git repository"));
        Ok(())
    }

    #[test]
    fn root_scratch_linked_checkout_counts_recent_detached_commits() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let base = fs::canonicalize(temp.path())?;
        let (_, checkout) = repository(&base)?;
        let worktree = base.join("outer");
        add_worktree(&checkout, &worktree, None)?;
        let nested = worktree.join(".scratch/inner");
        add_worktree(&checkout, &nested, None)?;
        let old = SystemTime::now() - Duration::from_secs(2 * 86_400);
        age(&worktree, old)?;
        age(&checkout.join(".git/worktrees"), old)?;
        run_git(
            &nested,
            &["commit", "--quiet", "--allow-empty", "-m", "recent"],
        )?;
        let kept = decide_once(inspect_tree(
            &worktree,
            worktree.metadata()?.dev(),
            old + Duration::from_secs(86_400),
            true,
        ))?
        .expect_err("the recent commit should keep the worktree");
        assert!(
            !kept.blocker && kept.reason.contains("changed recently"),
            "{kept:?}"
        );
        Ok(())
    }

    #[test]
    fn keeps_repositories_created_during_recovery() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let workspace = temp.path().join("workspace");
        fs::create_dir(&workspace)?;
        let old = SystemTime::now() - Duration::from_secs(8 * 86_400);
        age(&workspace, old)?;
        let checked = inspect_tree(
            &workspace,
            identity(&workspace)?.0,
            SystemTime::now(),
            false,
        )?;
        run_git(&workspace, &["init", "--bare", "new.git"])?;
        let error = remove_checked_tree(&workspace, None, &checked, BTreeMap::new()).unwrap_err();
        assert!(error.to_string().contains("changed Git layout"));
        assert!(workspace.join("new.git/HEAD").is_file());
        Ok(())
    }

    #[test]
    fn an_alias_to_a_worktree_ref_does_not_protect_detached_head() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let base = temp.path().canonicalize()?;
        let (_, source) = repository(&base)?;
        let checkout = base.join("detached");
        add_worktree(&source, &checkout, None)?;
        run_git(&checkout, &["checkout", "--detach"])?;
        run_git(
            &checkout,
            &["commit", "--quiet", "--allow-empty", "-m", "unreferenced"],
        )?;
        run_git(&checkout, &["update-ref", "refs/worktree/keep", "HEAD"])?;
        run_git(
            &checkout,
            &["symbolic-ref", "refs/keep/alias", "refs/worktree/keep"],
        )?;
        assert!(!head_is_referenced(&checkout)?);
        run_git(&checkout, &["update-ref", "refs/keep/archive", "HEAD"])?;
        assert!(head_is_referenced(&checkout)?);
        Ok(())
    }

    #[test]
    fn keeps_a_bare_repository_with_an_unreadable_worktree_registration() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let base = temp.path().canonicalize()?;
        let (_, source) = repository(&base)?;
        let parent = base.join("parent");
        fs::create_dir(&parent)?;
        let bare = parent.join("repo.git");
        run_git(
            &base,
            &[
                "clone",
                "--bare",
                source.to_str().unwrap(),
                bare.to_str().unwrap(),
            ],
        )?;
        let outside = base.join("outside");
        add_worktree(&bare, &outside, Some("local"))?;
        run_git(&bare, &["worktree", "lock", outside.to_str().unwrap()])?;
        let admin = admin_dir(&outside)?;
        let inside = parent.join("checkout");
        fs::rename(&outside, &inside)?;
        fs::write(admin.join("gitdir"), format!("{}/.git\n", inside.display()))?;
        assert!(check_outside_worktrees(&parent, &bare, false).is_ok());
        fs::rename(&inside, &outside)?;
        let error = check_outside_worktrees(&parent, &bare, false).unwrap_err();
        assert!(error.to_string().contains("has no matching checkout"));
        fs::remove_file(admin.join("gitdir"))?;
        assert!(
            !git(&bare, &["worktree", "list", "--porcelain"])?.contains(outside.to_str().unwrap())
        );
        let error = check_outside_worktrees(&parent, &bare, false).unwrap_err();
        assert!(error.to_string().contains("cannot verify worktrees"));
        assert!(error.to_string().contains("gitdir"));
        Ok(())
    }

    #[test]
    fn removes_outside_checkout_before_bundling_its_bare_repository() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let base = temp.path().canonicalize()?;
        let (_, source) = repository(&base)?;
        let parent = base.join("parent");
        add_worktree(&source, &parent, None)?;
        let bare = parent.join(".scratch/.build/redirect.git");
        fs::create_dir_all(bare.parent().unwrap())?;
        run_git(
            &base,
            &[
                "clone",
                "--bare",
                "--shared",
                source.to_str().unwrap(),
                bare.to_str().unwrap(),
            ],
        )?;
        assert!(bare.join("objects/info/alternates").is_file());
        let child = base.join("child");
        let checkout = child.join("checkout");
        add_worktree(&bare, &checkout, Some("local"))?;
        run_git(
            &checkout,
            &["commit", "--quiet", "--allow-empty", "-m", "preserve me"],
        )?;
        run_git(&bare, &["tag", "checkpoint", "local"])?;
        run_git(&bare, &["branch", "alias-target", "local"])?;
        fs::remove_file(bare.join("HEAD"))?;
        std::os::unix::fs::symlink("refs/heads/alias-target", bare.join("HEAD"))?;
        run_git(
            &bare,
            &[
                "symbolic-ref",
                "refs/remotes/saved/HEAD",
                "refs/heads/alias-target",
            ],
        )?;
        run_git(&bare, &["worktree", "lock", checkout.to_str().unwrap()])?;

        let old = SystemTime::now() - Duration::from_secs(8 * 86_400);
        let cutoff = old + Duration::from_secs(86_400);
        let device = base.metadata()?.dev();
        let check = |candidate: &Candidate, cutoff| {
            if candidate.kind == Kind::T3Worktree {
                check_worktree(&candidate.path, device, cutoff, || Ok(()), None)
            } else {
                inspect_tree(&candidate.path, device, cutoff, false)
            }
        };
        let candidates = || {
            vec![
                Candidate {
                    kind: Kind::T3Worktree,
                    path: parent.clone(),
                    device,
                    dev: None,
                },
                Candidate {
                    kind: Kind::TaskScratch,
                    path: child.clone(),
                    device,
                    dev: None,
                },
            ]
        };
        let age_workspaces = || -> Result<()> {
            age(&parent, old)?;
            age(&child, old)?;
            age(&source.join(".git/worktrees"), old)
        };
        age_workspaces()?;
        let mut blocked = Vec::new();
        run(candidates(), cutoff, &check, false, &mut blocked)?;
        assert!(parent.exists() && checkout.exists());
        assert_eq!(blocked.len(), 1);
        assert!(blocked[0].reason.contains(checkout.to_str().unwrap()));

        run_git(&bare, &["worktree", "unlock", checkout.to_str().unwrap()])?;
        age_workspaces()?;
        let expected = salvage::refs(&bare)?;
        blocked.clear();
        run(candidates(), cutoff, &check, false, &mut blocked)?;
        assert!(blocked.is_empty());
        assert!(!parent.exists() && !child.exists());
        let bundles = BUNDLES.with(|dir| dir.clone());
        let saved: Vec<salvage::Saved> = util::load_json(&bundles.join("saved.json"))?;
        let [
            salvage::Saved {
                place:
                    salvage::Place::Bundle {
                        file, links, stash, ..
                    },
                ..
            },
        ] = saved.as_slice()
        else {
            panic!("expected only a bundle, got {saved:?}");
        };
        fs::remove_dir_all(&source)?;
        let restored = base.join("restored.git");
        salvage::clone_bundle(file, &restored)?;
        links.restore(&restored, stash)?;
        assert_eq!(salvage::refs(&restored)?, expected);
        assert_eq!(
            git(&restored, &["log", "-1", "--format=%s", "local"])?,
            "preserve me"
        );
        fs::remove_dir_all(bundles)?;
        Ok(())
    }

    #[test]
    fn dev_worktrees_in_deep_project_groups_go_once_idle_and_committed() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let base = fs::canonicalize(temp.path())?;
        let dev = base.join("dev");
        let project = dev.join("group/team/projects/project");
        fs::create_dir_all(&project)?;
        let (_, checkout) = repository(&base)?;
        let primary = project.join("main");
        fs::rename(&checkout, &primary)?;
        let feature = project.join("feature");
        let locked = project.join("locked");
        let unusual = project.join("local\ncheckout");
        let mount = project.join("mount");
        let mounted_worktree = mount.join("group/worktree");
        let stale = project.join("stale-registration");
        let shallow = dev.join("project-feature");
        let elsewhere = base.join("elsewhere");
        let scratch = dev.join("scratch/task");
        for (path, branch) in [
            (&feature, "feature"),
            (&locked, "locked"),
            (&unusual, "unusual"),
            (&mounted_worktree, "mounted"),
            (&stale, "stale"),
            (&shallow, "shallow"),
            (&elsewhere, "elsewhere"),
            (&scratch, "scratch"),
        ] {
            fs::create_dir_all(path.parent().unwrap())?;
            add_worktree(&primary, path, Some(branch))?;
            run_git(path, &["commit", "--quiet", "--allow-empty", "-m", branch])?;
        }
        run_git(&primary, &["worktree", "lock", locked.to_str().unwrap()])?;
        fs::remove_file(stale.join(".git"))?;
        let plain = project.join("artifacts");
        fs::create_dir(&plain)?;
        assert_eq!(
            dev_worktrees(&dev, &BTreeSet::from([mount]))?
                .into_keys()
                .collect::<BTreeSet<_>>(),
            [&feature, &locked, &unusual, &shallow]
                .into_iter()
                .cloned()
                .collect()
        );
        let now = SystemTime::now();
        let max_age = Duration::from_secs(7 * 86_400);
        for path in [&base, &dev] {
            age(path, now - 2 * max_age)?;
        }
        let owners = Mutex::new(Vec::new());
        prune_dev(
            &dev,
            now - max_age,
            |worktree| {
                owners
                    .lock()
                    .expect("owners poisoned")
                    .push(worktree.to_owned());
                Ok(())
            },
            false,
            &mut Vec::new(),
        )?;
        for gone in [&feature, &unusual, &shallow, &mounted_worktree] {
            assert!(!gone.exists(), "{} was kept", gone.display());
        }
        run_git(&primary, &["rev-parse", "--verify", "feature"])?;
        for kept in [&primary, &locked, &plain, &stale, &elsewhere, &scratch] {
            assert!(kept.exists(), "{} was removed", kept.display());
        }
        let owners = owners.into_inner().expect("owners poisoned");
        assert!(owners.contains(&feature) && !owners.contains(&elsewhere));
        // A separate-git-dir primary can replace a registered worktree. It
        // has a .git file and a HEAD, but is not safe to remove as a worktree.
        let separate = base.join("separate.git");
        run_git(
            &stale,
            &[
                "init",
                "--quiet",
                "--separate-git-dir",
                separate.to_str().unwrap(),
            ],
        )?;
        run_git(
            &stale,
            &["commit", "--quiet", "--allow-empty", "-m", "replacement"],
        )?;
        let checked = check_worktree(
            &stale,
            stale.metadata()?.dev(),
            SystemTime::now() + max_age,
            || Ok(()),
            None,
        )?;
        let store = Store {
            bundles: &base.join("bundles"),
            note: String::new(),
            index: &base.join("saved.json"),
            checkouts: &[],
        };
        let error = remove(&stale, checked, &store, None).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("no longer a registered linked worktree")
        );
        assert!(stale.join(".git").is_file());
        Ok(())
    }

    #[test]
    fn decide_separates_keep_reasons_from_failures() {
        fn waiting<T>(reason: &str) -> std::result::Result<T, Kept> {
            Err(Kept {
                reason: reason.to_owned(),
                blocker: false,
                dependency: None,
                file_activity: None,
            })
        }
        assert_eq!(agree(1, Ok(1)).unwrap(), Ok(1));
        assert_eq!(
            agree(0, Ok(1)).unwrap(),
            waiting("changed during inspection")
        );
        let kept = decide_once(Err::<(), _>(keep("busy")).context("thread a")).unwrap();
        assert_eq!(kept, waiting("thread a: busy"));
        let kept = decide_once::<()>(Err(blocked("unpushed"))).unwrap();
        assert!(kept.is_err_and(|kept| kept.blocker));
        assert!(decide_once::<()>(Err(anyhow::anyhow!("format changed"))).is_err());
    }

    #[test]
    fn unreadable_directories_block_inspection_and_removal() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        // Root reads through permission bits, so there is nothing to test.
        if unsafe { libc::geteuid() } == 0 {
            return Ok(());
        }
        let root = tempfile::tempdir()?;
        let folder = root.path().join("candidate");
        let locked = folder.join("locked");
        fs::create_dir_all(&locked)?;
        run_git(&locked, &["init", "--bare", "hidden.git"])?;
        let device = folder.metadata()?.dev();
        let later = SystemTime::now() + Duration::from_secs(60);
        let checked = inspect_tree(&folder, device, later, false)?;
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000))?;
        let inspection = inspect_tree(&folder, device, later, false);
        let removal = remove_checked_tree(&folder, None, &checked, BTreeMap::new());
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o700))?;
        for error in [inspection.unwrap_err(), removal.unwrap_err()] {
            assert!(
                error
                    .downcast_ref::<Kept>()
                    .is_some_and(|keep| keep.blocker && keep.reason.contains("not readable")),
                "{error:#}"
            );
        }
        assert!(locked.join("hidden.git/HEAD").exists());
        Ok(())
    }

    #[test]
    fn prune_folders_removes_only_stale_directories() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = fs::canonicalize(temp.path())?;
        let now = SystemTime::now();
        let old = now - Duration::from_secs(10 * 86_400);
        let outside = tempfile::tempdir()?;
        fs::write(outside.path().join("keep"), b"x")?;
        let expired = root.join("expired");
        fs::create_dir_all(expired.join("deep"))?;
        fs::write(expired.join("deep/artifact"), b"x")?;
        std::os::unix::fs::symlink(outside.path(), expired.join("link"))?;
        let active = root.join("active");
        fs::create_dir_all(active.join("deep"))?;
        fs::write(active.join("deep/artifact"), b"x")?;
        age(&expired, old)?;
        age(&active, old)?;
        // A file created deep inside changes its directory: activity. An
        // in-place edit of an old file elsewhere is not looked at.
        fs::write(active.join("deep/new"), b"x")?;
        fs::write(expired.join("deep/artifact"), b"edited in place")?;
        fs::File::open(expired.join("deep/artifact"))?.set_modified(now)?;
        fs::create_dir(root.join("recent"))?;
        std::os::unix::fs::symlink("missing", root.join("broken"))?;
        fs::write(root.join("notes.txt"), b"x")?;
        let cutoff = now - Duration::from_secs(2 * 86_400);

        prune_folders("scratch", &root, cutoff, true, &mut Vec::new())?;
        assert!(expired.exists());
        prune_folders("scratch", &root, cutoff, false, &mut Vec::new())?;
        assert!(!expired.exists());
        for name in ["active", "recent", "broken", "notes.txt"] {
            assert!(
                fs::symlink_metadata(root.join(name)).is_ok(),
                "{name} was removed"
            );
        }
        assert!(outside.path().join("keep").exists());
        // A symlinked root is refused outright.
        let link = root.join("link-root");
        std::os::unix::fs::symlink(&active, &link)?;
        assert!(prune_folders("scratch", &link, cutoff, false, &mut Vec::new()).is_err());
        Ok(())
    }

    #[test]
    fn recent_sessions_keep_their_folders() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let database = temp.path().join("opencode.db");
        util::command_output(Command::new("sqlite3").arg(&database).arg(
            "CREATE TABLE session_v2 (directory TEXT, time_updated INTEGER);
             INSERT INTO session_v2 VALUES ('/old', 1000), ('/new/sub', 5000), ('/new/sub', 6000);",
        ))?;
        let sessions = session_activity(&database)?;
        let since = UNIX_EPOCH + Duration::from_millis(5500);
        assert!(check_sessions(&sessions, Path::new("/new"), since).is_err());
        assert!(check_sessions(&sessions, Path::new("/old"), since).is_ok());
        let later = UNIX_EPOCH + Duration::from_secs(10);
        assert!(check_sessions(&sessions, Path::new("/new"), later).is_ok());
        Ok(())
    }
}
