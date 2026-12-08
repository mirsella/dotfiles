//! A parallel walk of one workspace, in the manner of fast file finders: many
//! threads share a queue of directories and read each one once. It stays on
//! one filesystem and never follows a symlink.
//!
//! By default only directories are stat'ed: the listing already gives every
//! entry's type, and a directory's time moves whenever something inside it is
//! created, renamed or deleted, which is how builds, editors and agents write.
//! Nested `.git` directories, and a bare repository's linked-worktree folders,
//! are not walked for times: any `git status` rewrites the index, so their HEAD
//! and reflog times stand for them. Times inside package caches, such as
//! `target` or a directory with a `CACHEDIR.TAG`, are not activity either:
//! cache pruners such as `kache clean` delete there long after the last use.
//! Sizes need every file, so only `sweep`'s listing asks for them.
//!
//! While a run remembers, the threads it hands work to share one scan per
//! workspace and one look at running processes.
use anyhow::{Result, anyhow};
use std::io::Read;
use std::{
    cell::RefCell,
    collections::HashMap,
    ffi::OsStr,
    fs,
    io::ErrorKind,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::SystemTime,
};

/// What a walk found below a workspace.
#[derive(Debug)]
pub(crate) struct Scan {
    own_git: Option<PathBuf>,
    /// Disk usage on the workspace's filesystem, when sizes were asked for.
    pub(crate) size: Option<u64>,
    /// The newest change, and where; the workspace itself counts.
    pub(crate) newest: SystemTime,
    pub(crate) newest_path: PathBuf,
    /// Nested checkouts and whether to save their uncommitted changes.
    pub(crate) checkouts: Vec<(PathBuf, bool)>,
    /// Bare repositories to verify and save.
    pub(crate) bare: Vec<PathBuf>,
    /// Other filesystems and malformed Git entries.
    pub(crate) problems: Vec<String>,
    /// What another user's permissions hide, such as a container's data.
    pub(crate) unreadable: Vec<PathBuf>,
    /// Something disappeared mid-walk, so the workspace is in use.
    pub(crate) vanished: bool,
}

#[derive(Default)]
struct Found {
    size: u64,
    newest: Option<(SystemTime, PathBuf)>,
    checkouts: Vec<(PathBuf, bool)>,
    bare: Vec<PathBuf>,
    problems: Vec<String>,
    unreadable: Vec<PathBuf>,
    vanished: bool,
    error: Option<anyhow::Error>,
}

impl Found {
    fn saw(&mut self, time: SystemTime, path: impl FnOnce() -> PathBuf) {
        if self
            .newest
            .as_ref()
            .is_none_or(|(newest, _)| time > *newest)
        {
            self.newest = Some((time, path()));
        }
    }

    fn merge(&mut self, other: Found) {
        self.size += other.size;
        if let Some((time, path)) = other.newest {
            self.saw(time, || path);
        }
        self.checkouts.extend(other.checkouts);
        self.bare.extend(other.bare);
        self.problems.extend(other.problems);
        self.unreadable.extend(other.unreadable);
        self.vanished |= other.vanished;
        if self.error.is_none() {
            self.error = other.error;
        }
    }
}

/// Package cache directories have disposable working files. Their Git refs
/// can still be the only copy of a commit and need the usual recovery checks.
const CACHES: &[&[u8]] = &[
    b".build",
    b"node_modules",
    b"target",
    b".cargo",
    b".gradle",
    b".pnpm-store",
];

/// Whether `path` is a Cache Directory Tagging Specification tag, which caches
/// such as Cargo's home and SwiftPM's scratch directory put at their root.
fn cache_tag(path: &Path) -> bool {
    const SIGNATURE: &[u8] = b"Signature: 8a477f597d28d172789f06886806bc55";
    let mut head = [0; SIGNATURE.len()];
    fs::File::open(path)
        .and_then(|mut file| file.read_exact(&mut head))
        .is_ok()
        && head == SIGNATURE
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GitScan {
    Save,
    Cache,
    /// Inside a nested `.git` directory.
    Ignore,
    /// A bare repository's `worktrees` directory: each entry is a linked
    /// worktree's Git folder.
    Worktrees,
}

/// A directory to read, and its own time when that may count as activity:
/// whether it does depends on whether its listing tags it as a cache.
type Job = (PathBuf, GitScan, Option<SystemTime>);

struct Walk<'a> {
    device: u64,
    own_git: Option<&'a Path>,
    stop_at: Option<SystemTime>,
    sizes: bool,
    /// Work shared with idle workers; each worker mostly runs its own stack.
    shared: Mutex<Vec<Job>>,
    ready: Condvar,
    idle: AtomicUsize,
    /// Directories found and not yet read, in any stack: zero means done.
    pending: AtomicUsize,
    stop: AtomicBool,
}

impl Walk<'_> {
    /// Wait for shared work, or for the walk to end.
    fn take(&self) -> Option<Job> {
        let mut shared = self.shared.lock().expect("scan queue poisoned");
        loop {
            if self.stop.load(Ordering::Relaxed) {
                return None;
            }
            if let Some(job) = shared.pop() {
                return Some(job);
            }
            if self.pending.load(Ordering::Acquire) == 0 {
                return None;
            }
            self.idle.fetch_add(1, Ordering::AcqRel);
            shared = self.ready.wait(shared).expect("scan queue poisoned");
            self.idle.fetch_sub(1, Ordering::AcqRel);
        }
    }

    /// Wake everyone, under the lock so no waiter misses it.
    fn wake_all(&self) {
        let _shared = self.shared.lock().expect("scan queue poisoned");
        self.ready.notify_all();
    }

    fn halt(&self) {
        self.stop.store(true, Ordering::Relaxed);
        self.wake_all();
    }

    fn work(&self) -> Found {
        let mut found = Found::default();
        let mut stack = Vec::new();
        while let Some((directory, git, time)) = stack.pop().or_else(|| self.take()) {
            if self.stop.load(Ordering::Relaxed) {
                break;
            }
            let children = self.read(&directory, git, time, &mut found);
            self.pending.fetch_add(children.len(), Ordering::AcqRel);
            stack.extend(children);
            if found.error.is_some()
                || self
                    .stop_at
                    .zip(found.newest.as_ref())
                    .is_some_and(|(stop, (newest, _))| *newest >= stop)
            {
                self.halt();
                break;
            }
            // Share half the stack, oldest first, only when someone is idle.
            let idle = self.idle.load(Ordering::Acquire);
            if idle > 0 && stack.len() > 1 {
                let give = (stack.len() / 2).max(1);
                let mut shared = self.shared.lock().expect("scan queue poisoned");
                shared.extend(stack.drain(..give));
                drop(shared);
                if give >= idle {
                    self.ready.notify_all();
                } else {
                    for _ in 0..give {
                        self.ready.notify_one();
                    }
                }
            }
            if self.pending.fetch_sub(1, Ordering::AcqRel) == 1 {
                self.wake_all();
            }
        }
        found
    }

    /// A nested repository's own activity, without walking its objects.
    fn note_repository(&self, git_dir: &Path, found: &mut Found) {
        for name in ["HEAD", "logs/HEAD"] {
            let path = git_dir.join(name);
            if let Ok(time) = path.symlink_metadata().and_then(|info| info.modified()) {
                found.saw(time, || path);
            }
        }
    }

    /// Read one directory; returns its subdirectories to walk.
    fn read(
        &self,
        directory: &Path,
        git: GitScan,
        time: Option<SystemTime>,
        found: &mut Found,
    ) -> Vec<Job> {
        let mut subdirectories = Vec::new();
        let entries = match fs::read_dir(directory) {
            Ok(entries) => entries,
            // Files another user owns, such as a container's data.
            Err(error) if error.kind() == ErrorKind::PermissionDenied => {
                if let Some(time) = time {
                    found.saw(time, || directory.to_owned());
                }
                found.unreadable.push(directory.to_owned());
                return subdirectories;
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {
                found.vanished = true;
                return subdirectories;
            }
            Err(error) => {
                found.error = Some(anyhow!(error).context(format!("read {}", directory.display())));
                return subdirectories;
            }
        };
        // A directory holding HEAD, objects and refs is a bare repository.
        let mut bare = [false; 3];
        let mut checkout = false;
        let mut registrations = None;
        let mut tagged = false;
        // Held back until the listing shows whether this directory is a tagged cache.
        let mut newest = time.map(|time| (time, directory.to_owned()));
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    found.error =
                        Some(anyhow!(error).context(format!("read {}", directory.display())));
                    return subdirectories;
                }
            };
            // The type comes with the directory listing, so a symlink costs
            // nothing: its own time says nothing about use and it is not followed.
            let Ok(kind) = entry.file_type() else {
                found.vanished = true;
                continue;
            };
            let name = entry.file_name();
            if git == GitScan::Save || git == GitScan::Cache {
                match name.to_str() {
                    Some("HEAD") if kind.is_file() || kind.is_symlink() => bare[0] = true,
                    Some("objects") if kind.is_dir() || kind.is_symlink() => bare[1] = true,
                    Some("refs") if kind.is_dir() || kind.is_symlink() => bare[2] = true,
                    Some("CACHEDIR.TAG") if kind.is_file() => tagged = cache_tag(&entry.path()),
                    Some(".git") if kind.is_symlink() => found
                        .problems
                        .push(format!("{} is a symlink", entry.path().display())),
                    _ => {}
                }
            }
            if kind.is_symlink() {
                continue;
            }
            let is_git = name == OsStr::new(".git");
            if is_git {
                let path = entry.path();
                if self.own_git == Some(path.as_path()) {
                    if !kind.is_file() {
                        found
                            .problems
                            .push("its .git is not a linked worktree's".into());
                    }
                } else {
                    checkout = true;
                }
            }
            // Without sizes, a file's own time is not needed: the directory's
            // time covers every file created, renamed or deleted in it.
            if !kind.is_dir() && !self.sizes {
                continue;
            }
            // Stat relative to the open directory, not by full path.
            let info = match entry.metadata() {
                Ok(info) => info,
                Err(error) if error.kind() == ErrorKind::NotFound => {
                    found.vanished = true;
                    continue;
                }
                Err(error) if error.kind() == ErrorKind::PermissionDenied => {
                    found.unreadable.push(entry.path());
                    continue;
                }
                Err(error) => {
                    found.error =
                        Some(anyhow!(error).context(format!("stat {}", entry.path().display())));
                    return subdirectories;
                }
            };
            if info.dev() != self.device {
                found.problems.push(format!(
                    "{} is on another filesystem",
                    entry.path().display()
                ));
                continue;
            }
            found.size += info.blocks() * 512;
            // Inside a Git folder only HEAD and the reflog count: any
            // `git status` rewrites the index, and with it the folder's time.
            let git_folder = is_git || git == GitScan::Worktrees;
            let cache = CACHES.contains(&name.as_encoded_bytes());
            let mut own_time = None;
            if !git_folder
                && !cache
                && git == GitScan::Save
                && let Ok(time) = info.modified()
            {
                if kind.is_dir() && name == "worktrees" {
                    registrations = Some((time, entry.path()));
                } else if kind.is_dir() {
                    // The directory counts its own time once it is read.
                    own_time = Some(time);
                } else if newest.as_ref().is_none_or(|(newest, _)| time > *newest) {
                    newest = Some((time, entry.path()));
                }
            }
            if kind.is_dir() {
                if git_folder {
                    self.note_repository(&entry.path(), found);
                }
                if !git_folder || self.sizes {
                    let path = entry.path();
                    let child_git = if git_folder || git == GitScan::Ignore {
                        GitScan::Ignore
                    } else if cache {
                        GitScan::Cache
                    } else {
                        git
                    };
                    subdirectories.push((path, child_git, own_time));
                }
            }
        }
        if tagged {
            for (_, git, time) in &mut subdirectories {
                *time = None;
                if *git == GitScan::Save {
                    *git = GitScan::Cache;
                }
            }
        } else if let Some((time, path)) = newest {
            found.saw(time, || path);
        }
        if checkout && (git == GitScan::Save || git == GitScan::Cache) {
            let root_scratch = self
                .own_git
                .and_then(Path::parent)
                .is_some_and(|root| directory.starts_with(root.join(".scratch")));
            let save_changes = git == GitScan::Save && !tagged && !root_scratch;
            found.checkouts.push((directory.to_owned(), save_changes));
        }
        if bare == [true; 3] {
            found.bare.push(directory.to_owned());
            for (path, git, _) in &mut subdirectories {
                if path.file_name() == Some(OsStr::new("worktrees")) {
                    *git = GitScan::Worktrees;
                }
            }
            // Removing a Git registration is not new activity in its owner.
            // The entries inside still count, including newly added worktrees.
        } else if !tagged && let Some((time, path)) = registrations {
            found.saw(time, || path);
        }
        subdirectories
    }
}

/// Scans running now; concurrent scans split the cores between them.
static ACTIVE: AtomicUsize = AtomicUsize::new(0);

struct Active;

impl Active {
    fn enter() -> Self {
        ACTIVE.fetch_add(1, Ordering::AcqRel);
        Self
    }
}

impl Drop for Active {
    fn drop(&mut self) {
        ACTIVE.fetch_sub(1, Ordering::AcqRel);
    }
}

fn cores() -> usize {
    std::thread::available_parallelism().map_or(8, |count| count.get().min(64))
}

fn workers() -> usize {
    // Metadata lookups wait on the kernel and the disk, not on CPU: one per core.
    (cores() / ACTIVE.load(Ordering::Acquire).max(1)).max(2)
}

/// Walk `root`, which lies on `device`. A linked worktree passes its own
/// `.git` file as `own_git`. With `stop_at`, the walk ends at the first change
/// that recent, and the result says only that.
pub(crate) fn scan(
    root: &Path,
    device: u64,
    own_git: Option<&Path>,
    stop_at: Option<SystemTime>,
    sizes: bool,
) -> Result<Scan> {
    let _active = Active::enter();
    let info = root.symlink_metadata()?;
    let walk = Walk {
        device,
        own_git,
        stop_at,
        sizes,
        shared: Mutex::new(vec![(root.to_owned(), GitScan::Save, None)]),
        ready: Condvar::new(),
        idle: AtomicUsize::new(0),
        pending: AtomicUsize::new(1),
        stop: AtomicBool::new(false),
    };
    let mut found = Found::default();
    found.saw(info.modified()?, || root.to_owned());
    std::thread::scope(|scope| {
        let threads: Vec<_> = (0..workers())
            .map(|_| scope.spawn(|| walk.work()))
            .collect();
        for thread in threads {
            found.merge(thread.join().expect("scan worker panicked"));
        }
    });
    if let Some(error) = found.error {
        return Err(error);
    }
    let (newest, newest_path) = found.newest.expect("the root was recorded");
    found.checkouts.sort();
    found.bare.sort();
    found.problems.sort();
    Ok(Scan {
        own_git: own_git.map(Path::to_owned),
        size: sizes.then_some(found.size),
        newest,
        newest_path,
        checkouts: found.checkouts,
        bare: found.bare,
        problems: found.problems,
        unreadable: found.unreadable,
        vanished: found.vanished,
    })
}

/// What one remembering run shares between its threads.
#[derive(Default)]
struct Memory {
    scans: Mutex<HashMap<PathBuf, Arc<Scan>>>,
    processes: Mutex<Option<Arc<Vec<ProcessPath>>>>,
}

thread_local! {
    static MEMORY: RefCell<Option<Arc<Memory>>> = const { RefCell::new(None) };
}

fn memory() -> Option<Arc<Memory>> {
    MEMORY.with_borrow(Clone::clone)
}

/// Keep complete scans and the process list until the guard drops. Only a
/// read-only pass may do this: removal must judge fresh state.
/// Inside a remembering run, the run's memory stays in use.
pub(crate) fn remember() -> Remembering {
    if remembering() {
        return Remembering(false);
    }
    MEMORY.set(Some(Arc::default()));
    Remembering(true)
}

pub(crate) struct Remembering(bool);

impl Drop for Remembering {
    fn drop(&mut self) {
        if self.0 {
            MEMORY.set(None);
        }
    }
}

pub(crate) fn remembering() -> bool {
    MEMORY.with_borrow(Option::is_some)
}

/// The complete scan of `root` this run already holds, if any.
pub(crate) fn remembered(root: &Path) -> Option<Arc<Scan>> {
    let memory = memory()?;
    let scans = memory.scans.lock().expect("scan memory poisoned");
    scans.get(root).cloned()
}

/// A complete scan of `root`, walked once per run while remembering. A scan
/// with sizes also answers a request without them.
pub(crate) fn complete(
    root: &Path,
    device: u64,
    own_git: Option<&Path>,
    sizes: bool,
) -> Result<Arc<Scan>> {
    if let Some(scan) = remembered(root)
        .filter(|scan| scan.own_git.as_deref() == own_git && (scan.size.is_some() || !sizes))
    {
        return Ok(scan);
    }
    let scan = Arc::new(scan(root, device, own_git, None, sizes)?);
    if let Some(memory) = memory() {
        let mut scans = memory.scans.lock().expect("scan memory poisoned");
        scans.insert(root.to_owned(), scan.clone());
    }
    Ok(scan)
}

/// A process's current working directory or one of its open files.
pub(crate) struct ProcessPath {
    pub pid: u32,
    pub name: Arc<str>,
    pub path: PathBuf,
    pub open_file: bool,
}

/// Paths running processes use, read once per run while remembering.
pub(crate) fn processes(
    load: impl FnOnce() -> Result<Vec<ProcessPath>>,
) -> Result<Arc<Vec<ProcessPath>>> {
    let Some(memory) = memory() else {
        return Ok(Arc::new(load()?));
    };
    let mut cached = memory.processes.lock().expect("process memory poisoned");
    if let Some(paths) = cached.as_ref() {
        return Ok(paths.clone());
    }
    let paths = Arc::new(load()?);
    *cached = Some(paths.clone());
    Ok(paths)
}

/// Map `items` on several threads, in order. Each thread shares this run's
/// memory, and the scans inside split the cores between them.
pub(crate) fn parallel<T: Sync, R: Send>(items: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let threads = items.len().min(16);
    if threads <= 1 {
        return items.iter().map(f).collect();
    }
    let shared = memory();
    let next = AtomicUsize::new(0);
    let mut results: Vec<(usize, R)> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads)
            .map(|_| {
                scope.spawn(|| {
                    MEMORY.set(shared.clone());
                    let mut done = Vec::new();
                    loop {
                        let index = next.fetch_add(1, Ordering::Relaxed);
                        let Some(item) = items.get(index) else {
                            break;
                        };
                        done.push((index, f(item)));
                    }
                    MEMORY.set(None);
                    done
                })
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|worker| worker.join().expect("parallel worker panicked"))
            .collect()
    });
    results.sort_by_key(|(index, _)| *index);
    results.into_iter().map(|(_, result)| result).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn age(path: &Path, time: SystemTime) -> Result<()> {
        fs::File::open(path)?.set_modified(time)?;
        Ok(())
    }

    #[test]
    fn scans_sizes_times_checkouts_and_problems_without_following_symlinks() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("workspace");
        let old = SystemTime::now() - Duration::from_secs(10 * 86_400);
        // Discover Git repositories even where working files are disposable.
        let caches = [
            "node_modules/dep/.git",
            ".build/repositories/swift/objects",
            ".build/repositories/swift/refs",
            "home/git/db/dep/objects",
            "home/git/db/dep/refs",
        ];
        for dir in [
            "a/b/c",
            "clone/.git/objects",
            "bare/objects",
            "bare/refs",
            "bare/worktrees/linked",
        ]
        .into_iter()
        .chain(caches)
        {
            fs::create_dir_all(root.join(dir))?;
        }
        fs::write(root.join("a/b/c/data"), vec![7u8; 64 * 1024])?;
        fs::write(root.join("clone/.git/HEAD"), "ref: refs/heads/main\n")?;
        fs::write(root.join("clone/.git/index"), "")?;
        fs::write(root.join("bare/HEAD"), "ref: refs/heads/main\n")?;
        fs::write(root.join("bare/worktrees/linked/HEAD"), "0000\n")?;
        fs::write(root.join("bare/worktrees/linked/index"), "")?;
        fs::write(
            root.join("node_modules/dep/.git/HEAD"),
            "ref: refs/heads/main\n",
        )?;
        fs::write(
            root.join(".build/repositories/swift/HEAD"),
            "ref: refs/heads/main\n",
        )?;
        // Any directory tagged as a cache, such as a Cargo home under scratch.
        fs::write(root.join("home/git/db/dep/HEAD"), "ref: refs/heads/main\n")?;
        fs::write(
            root.join("home/CACHEDIR.TAG"),
            "Signature: 8a477f597d28d172789f06886806bc55\n# a cache\n",
        )?;
        fs::write(root.join(".git"), "gitdir: elsewhere\n")?;
        let outside = temp.path().join("outside");
        fs::create_dir(&outside)?;
        fs::write(outside.join("big"), vec![1u8; 1 << 20])?;
        std::os::unix::fs::symlink(&outside, root.join("link"))?;
        let file = root.join("a/b/c/data");
        let directory = root.join("a/b");
        let mut all = vec![root.clone()];
        for entry in [
            "a",
            "a/b",
            "a/b/c",
            "a/b/c/data",
            "clone",
            "clone/.git",
            "clone/.git/objects",
            "clone/.git/HEAD",
            "clone/.git/index",
            "bare",
            "bare/objects",
            "bare/refs",
            "bare/HEAD",
            "bare/worktrees",
            "bare/worktrees/linked",
            "bare/worktrees/linked/HEAD",
            "bare/worktrees/linked/index",
            ".git",
            "node_modules",
            "node_modules/dep",
            "node_modules/dep/.git",
            "node_modules/dep/.git/HEAD",
            ".build",
            ".build/repositories",
            ".build/repositories/swift",
            ".build/repositories/swift/objects",
            ".build/repositories/swift/refs",
            ".build/repositories/swift/HEAD",
            "home",
            "home/CACHEDIR.TAG",
            "home/git",
            "home/git/db",
            "home/git/db/dep",
            "home/git/db/dep/objects",
            "home/git/db/dep/refs",
            "home/git/db/dep/HEAD",
        ] {
            all.push(root.join(entry));
        }
        for path in &all {
            age(path, old)?;
        }
        age(&directory, old + Duration::from_secs(30))?;
        age(&file, old + Duration::from_secs(60))?;
        let device = root.metadata()?.dev();
        let own = root.join(".git");

        let full = scan(&root, device, Some(&own), None, true)?;
        let size = full.size.expect("sizes were asked for");
        assert!(size >= 64 * 1024 && size < 1 << 20, "{size}");
        assert_eq!(full.newest_path, file);
        assert_eq!(
            full.checkouts,
            vec![
                (root.join("clone"), true),
                (root.join("node_modules/dep"), false)
            ]
        );
        assert_eq!(
            full.bare,
            vec![
                root.join(".build/repositories/swift"),
                root.join("bare"),
                root.join("home/git/db/dep"),
            ]
        );
        assert!(full.problems.is_empty(), "{:?}", full.problems);
        assert!(!full.vanished);

        // Without sizes only directories, and a nested repository's HEAD, count.
        let names = scan(&root, device, Some(&own), None, false)?;
        assert_eq!(names.size, None);
        assert_eq!(names.newest_path, directory);
        assert_eq!(names.checkouts, full.checkouts);
        assert_eq!(names.bare, full.bare);
        assert_eq!(names.problems, full.problems);
        age(&root.join("clone/.git/HEAD"), old + Duration::from_secs(90))?;
        let names = scan(&root, device, Some(&own), None, false)?;
        assert_eq!(names.newest_path, root.join("clone/.git/HEAD"));
        // A `git status` refreshing the index, and the folder time its
        // rename leaves, are not activity in either mode.
        age(
            &root.join("clone/.git/index"),
            old + Duration::from_secs(120),
        )?;
        age(&root.join("clone/.git"), old + Duration::from_secs(120))?;
        // Nor in a bare repository's linked-worktree folder.
        let linked = root.join("bare/worktrees/linked");
        age(&linked.join("index"), old + Duration::from_secs(120))?;
        age(&linked, old + Duration::from_secs(120))?;
        for sizes in [false, true] {
            let refreshed = scan(&root, device, Some(&own), None, sizes)?;
            assert_eq!(refreshed.newest_path, root.join("clone/.git/HEAD"));
        }

        // Stopping early still names a change at least that recent.
        let stopped = scan(
            &root,
            device,
            Some(&own),
            Some(old + Duration::from_secs(1)),
            true,
        )?;
        assert!(stopped.newest > old);
        Ok(())
    }

    #[test]
    fn cache_pruning_is_not_activity() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("workspace");
        for dir in [
            "src",
            "target/debug",
            ".scratch/build/deps",
            "node_modules/dep",
        ] {
            fs::create_dir_all(root.join(dir))?;
        }
        fs::write(
            root.join(".scratch/build/CACHEDIR.TAG"),
            "Signature: 8a477f597d28d172789f06886806bc55\n",
        )?;
        let old = SystemTime::now() - Duration::from_secs(10 * 86_400);
        for entry in [
            "",
            "src",
            ".scratch",
            ".scratch/build",
            ".scratch/build/CACHEDIR.TAG",
            ".scratch/build/deps",
            "node_modules",
            "node_modules/dep",
            "target",
            "target/debug",
        ] {
            age(&root.join(entry), old)?;
        }
        age(&root.join("src"), old + Duration::from_secs(30))?;
        // A pruner deleting build outputs touches only the folders inside caches.
        let pruned = old + Duration::from_secs(600);
        for entry in [
            "target",
            "target/debug",
            "node_modules/dep",
            ".scratch/build",
            ".scratch/build/deps",
        ] {
            age(&root.join(entry), pruned)?;
        }
        let device = root.metadata()?.dev();
        for sizes in [false, true] {
            let found = scan(&root, device, None, None, sizes)?;
            assert_eq!(found.newest_path, root.join("src"));
        }
        // The folder holding a cache still moves when the cache itself goes.
        age(&root.join(".scratch"), pruned)?;
        let found = scan(&root, device, None, None, false)?;
        assert_eq!(found.newest_path, root.join(".scratch"));
        Ok(())
    }

    #[test]
    fn scans_are_shared_only_while_remembering() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("workspace");
        fs::create_dir_all(root.join(".scratch/clone/.git"))?;
        let bare = root.join(".scratch/mirror");
        fs::create_dir_all(bare.join("objects"))?;
        fs::create_dir(bare.join("refs"))?;
        fs::write(bare.join("HEAD"), "ref: refs/heads/main\n")?;
        let device = root.metadata()?.dev();
        let first = complete(&root, device, None, false)?;
        assert!(!Arc::ptr_eq(&first, &complete(&root, device, None, false)?));
        let guard = remember();
        let names = complete(&root, device, None, false)?;
        // Other threads of the run see the same scan.
        let seen = parallel(&[0, 1, 2], |_| remembered(&root).is_some());
        assert_eq!(seen, vec![true; 3]);
        assert!(Arc::ptr_eq(&names, &complete(&root, device, None, false)?));
        // Asking for sizes walks again, and that scan answers both.
        let sized = complete(&root, device, None, true)?;
        assert!(!Arc::ptr_eq(&names, &sized));
        assert!(Arc::ptr_eq(&sized, &complete(&root, device, None, false)?));
        assert_eq!(sized.checkouts, vec![(root.join(".scratch/clone"), true)]);
        assert_eq!(sized.bare, vec![bare]);
        assert!(sized.problems.is_empty(), "{:?}", sized.problems);
        // A worktree scan cannot reuse plain-folder Git discovery.
        let with_worktree = complete(&root, device, Some(&root.join(".git")), false)?;
        assert!(!Arc::ptr_eq(&with_worktree, &sized));
        assert_eq!(
            with_worktree.checkouts,
            vec![(root.join(".scratch/clone"), false)]
        );
        assert_eq!(with_worktree.bare, sized.bare);
        drop(guard);
        assert!(remembered(&root).is_none());
        Ok(())
    }

    #[test]
    fn parallel_keeps_order() {
        let items: Vec<u32> = (0..100).collect();
        assert_eq!(
            parallel(&items, |n| n * 2),
            (0..100).map(|n| n * 2).collect::<Vec<_>>()
        );
    }
}
