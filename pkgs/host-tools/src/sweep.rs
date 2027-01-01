//! `sweep`: the disk cleanup for agent work. The hourly `sweep` user timer
//! runs `sweep auto`; the other commands inspect and steer it by hand.
//!
//! It covers five categories. Workspaces: task scratch under ~/dev/scratch,
//! T3's scratch folders and worktrees, OpenCode's worktrees and linked
//! worktrees under ~/dev. T3's own worktree cleanup stays disabled so this is
//! the only owner; T3 still prunes its logs and browser artifacts. Builds:
//! idle Cargo build directories in workspaces (`builds`). Trash: desktop
//! Trash entries (`trash`). Caches: package manager leftovers (`caches`).
//! Scratch: old Nix build links and `.scratch/` folders in the primary
//! checkouts under ~/dev (`scratch`); the timer only removes the links.
//!
//! Every command shares one engine. `Sources` lists the candidates and checks
//! them all in parallel, the ones that need no T3 state while it loads.
//! Activity is read cheaply: directory changes, Git's own files, changed
//! files Git would lose, and owner state; never every file's time. A cleanup
//! rechecks what passed against fresh state before removing it; `status`
//! classifies everything, estimates when it goes and caches sizes. An idle
//! workspace that cannot go without losing work raises one notification when
//! it first blocks, and a failed run one per distinct failure; reported.json in
//! the state directory remembers what was said.
mod builds;
mod caches;
mod desktop;
mod listing;
mod restore;
mod scratch;
mod trash;
mod workspaces;

use crate::{
    attention, monitoring,
    salvage::{self, Place, Saved, Watched},
    t3_cleanup, tree_scan,
    util::{load_json, store_json},
    worktree_prune::{
        self, Blocked, Candidate, Decision, Fingerprint, Kept, Kind, Precheck, decide_once,
    },
};
use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, Local};
use listing::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs,
    io::{BufRead, IsTerminal, Write},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use workspaces::*;

/// Idle days before any managed workspace goes: agent and ~/dev worktrees,
/// scratch, and T3 workspaces no thread owns.
pub(crate) const RETENTION_DAYS: u64 = 3;
/// T3 threads listed under each workspace in the attention notification.
const THREAD_LINKS: usize = 5;

fn cutoff(now: SystemTime, days: u64) -> Result<SystemTime> {
    now.checked_sub(Duration::from_secs(days.saturating_mul(86_400)))
        .context("invalid retention period")
}

/// The timer's state directory, shared with every command: keep.json,
/// reported.json and the lock.
pub(crate) fn state_dir(home: &Path) -> PathBuf {
    std::env::var_os("STATE_DIRECTORY")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local/state/sweep"))
}

/// A path relative to HOME, as `sweep` prints it.
fn relative(path: &Path, home: &Path) -> String {
    match path.strip_prefix(home) {
        Ok(relative) => relative.display().to_string(),
        Err(_) => path.display().to_string(),
    }
}

/// Resolve the parent, but keep the final directory entry (not a symlink target).
fn entry_path(path: &Path) -> Result<PathBuf> {
    match path.file_name() {
        Some(name) => {
            let parent = path.parent().filter(|path| !path.as_os_str().is_empty());
            Ok(parent.unwrap_or(Path::new(".")).canonicalize()?.join(name))
        }
        None => Ok(path.canonicalize()?),
    }
}

fn input_paths(home: &Path, path: &Path) -> impl Iterator<Item = PathBuf> {
    std::iter::once(path.to_owned()).chain(path.is_relative().then(|| home.join(path)))
}

/// What the notifications already covered.
#[derive(Default, Deserialize, Serialize)]
struct Reported {
    blocked: BTreeSet<PathBuf>,
    failure: Option<String>,
}

/// Notify about newly blocked workspaces and new failures, then remember them.
/// `links` lists the T3 threads behind each workspace, for the T3 Code thread.
fn report(
    home: &Path,
    blocked: &[Blocked],
    links: &BTreeMap<PathBuf, Vec<String>>,
    failure: Option<String>,
) -> Result<()> {
    let dir = state_dir(home);
    let file = dir.join("reported.json");
    // A damaged record only repeats notifications.
    let previous: Reported = load_json(&file).unwrap_or_else(|error| {
        eprintln!("Ignoring {error:#}");
        Reported::default()
    });
    let current: BTreeSet<_> = blocked.iter().map(|entry| entry.path.clone()).collect();
    let new: Vec<_> = blocked
        .iter()
        .filter(|entry| !previous.blocked.contains(&entry.path))
        .collect();
    let mut reported = Reported {
        // Unblocked paths are forgotten, so they notify again if they block again.
        blocked: previous.blocked.intersection(&current).cloned().collect(),
        failure: None,
    };
    if !new.is_empty() {
        let line = |entry: &Blocked| {
            let reason = entry.reason.replace(&format!("{}/", home.display()), "~/");
            format!("~/{}: {reason}", relative(&entry.path, home))
        };
        let mut body: Vec<_> = new.iter().take(8).map(|entry| line(entry)).collect();
        if new.len() > 8 {
            body.push(format!("…and {} more", new.len() - 8));
        }
        body.push(format!(
            "\n{} blocked in total. Ask T3 Code to investigate and suggest a lasting fix in Sweep.",
            current.len()
        ));
        let details = blocked
            .iter()
            .map(|entry| {
                let mut text = format!("- {}", line(entry));
                if let Some(links) = links.get(&entry.path) {
                    text.push_str(&format!("\n  T3 threads: {}", links.join(", ")));
                }
                text
            })
            .collect::<Vec<_>>()
            .join("\n");
        let request = attention::Request {
            summary: match new.len() {
                1 => "An idle workspace needs attention".to_owned(),
                count => format!("{count} idle workspaces need attention"),
            },
            body: body.join("\n"),
            details,
        };
        match attention::post(&dir, &request) {
            Ok(()) => reported.blocked = current,
            Err(error) => eprintln!("Could not show the attention notification: {error:#}"),
        }
    }
    if let Some(failure) = failure {
        reported.failure = previous.failure.clone();
        if previous.failure.as_ref() != Some(&failure) {
            let details: String = failure.chars().take(600).collect();
            let body = format!("{details}\n\nSee journalctl --user -u sweep");
            // Headless hosts have no notification daemon; the journal keeps the details.
            match monitoring::storage_alert("Sweep cleanup failed", &body, true) {
                Ok(()) => reported.failure = Some(failure),
                Err(error) => eprintln!("Could not show the notification: {error:#}"),
            }
        }
    }
    store_json(&file, &reported)
}

/// The hourly run: remove what is due, then notify about what needs attention.
fn auto(home: &Path, select: &Select) -> Result<()> {
    let dir = state_dir(home);
    let Some(_lock) = try_lock(&dir)? else {
        println!("Sweep skipped: another sweep command holds the lock.");
        return Ok(());
    };
    let mut blocked = Vec::new();
    let mut links = BTreeMap::new();
    let mut failures = Vec::new();
    let cutoff = cutoff(SystemTime::now(), RETENTION_DAYS)?;
    match Keeps::load(&dir) {
        Ok(keeps) => {
            let sources = select.covers(Category::Workspaces).then(|| {
                println!("Checking workspaces for cleanup…");
                let (sources, result) = cleanup(
                    home,
                    cutoff,
                    &keeps,
                    None,
                    false,
                    select.t3_offline,
                    &mut blocked,
                );
                links = sources.thread_links(&blocked);
                failures.extend(result.err().map(|error| format!("{error:#}")));
                sources
            });
            if select.covers(Category::Builds) {
                let sources = sources.unwrap_or_else(|| {
                    let mut sources = Sources::list(home, select.t3_offline);
                    sources.join_t3();
                    sources
                });
                if let Err(error) = builds::auto(&sources, &keeps) {
                    failures.push(format!("Builds: {error:#}"));
                }
            }
        }
        Err(error) => failures.push(format!("{error:#}")),
    }
    let now = SystemTime::now();
    if select.covers(Category::Trash) {
        match trash::remove(home, None, |_| Some(now)) {
            Ok(0) => {}
            Ok(count) => println!("Removed {count} Trash entries."),
            Err(error) => failures.push(format!("Trash: {error:#}")),
        }
    }
    if select.covers(Category::Caches) {
        match caches::remove(home, caches::Keep(None), |_, _| Some(now)) {
            Ok(lines) => lines.iter().for_each(|line| println!("{line}")),
            Err(error) => failures.push(format!("Caches: {error:#}")),
        }
    }
    if select.covers(Category::Scratch) {
        // Only the links: a person decides about the folders.
        let links = Keeps::load(&dir)
            .and_then(|keeps| scratch::remove_links(home, &keeps, None, |_| Some(now)));
        if let Err(error) = links {
            failures.push(format!("Nix build links: {error:#}"));
        }
    }
    for entry in &blocked {
        println!(
            "Needs attention: {}: {}",
            entry.path.display(),
            entry.reason
        );
        if let Some(links) = links.get(&entry.path) {
            println!("  T3 threads: {}", links.join(", "));
        }
    }
    let failure = (!failures.is_empty()).then(|| failures.join("\n"));
    if let Err(error) = report(home, &blocked, &links, failure.clone()) {
        eprintln!("Could not record the notifications: {error:#}");
    }
    match failure {
        Some(failure) => bail!("{failure}"),
        None => Ok(()),
    }
}

/// Paths `sweep keep` protects in place, with an optional end in Unix seconds.
#[derive(Default, Serialize, Deserialize)]
pub(crate) struct Keeps(BTreeMap<PathBuf, Option<u64>>);

/// Removing a workspace would remove this path or part of its contents.
fn overlaps(workspace: &Path, kept: &Path) -> bool {
    kept.starts_with(workspace) || workspace.starts_with(kept)
}

/// The outermost removal unit that contains an item. A hold protects its
/// contents too, even when sweep lists a nested workspace separately.
fn protection_root<'a>(path: &Path, candidates: &'a [Candidate]) -> Option<&'a Path> {
    candidates
        .iter()
        .map(|candidate| candidate.path.as_path())
        .filter(|workspace| path.starts_with(workspace))
        .min_by_key(|workspace| workspace.as_os_str().len())
}

fn unix(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

fn local(seconds: u64) -> String {
    DateTime::<Local>::from(UNIX_EPOCH + Duration::from_secs(seconds))
        .format("%a %d %b %H:%M")
        .to_string()
}

impl Keeps {
    pub(crate) fn load(dir: &Path) -> Result<Self> {
        load_json(&dir.join("keep.json"))
    }

    fn drop_expired(&mut self, now: SystemTime) {
        self.0
            .retain(|_, until| until.is_none_or(|until| until > unix(now)));
    }

    fn save(&mut self, dir: &Path, now: SystemTime) -> Result<()> {
        self.drop_expired(now);
        store_json(&dir.join("keep.json"), self)
    }

    /// Whether a hold names `dir` itself or something in it.
    fn holds_inside(&self, dir: &Path, now: SystemTime) -> bool {
        self.0
            .iter()
            .any(|(path, until)| until.is_none_or(|at| at > unix(now)) && path.starts_with(dir))
    }

    fn holds<'a>(
        &'a self,
        candidates: &[Candidate],
        now: SystemTime,
    ) -> impl Fn(&Path) -> Option<String> + 'a {
        let now = unix(now);
        let active: Vec<_> = self
            .0
            .iter()
            .filter(|(_, until)| until.is_none_or(|at| at > now))
            .map(|(path, until)| {
                let root = protection_root(path, candidates).unwrap_or(path);
                (root.to_owned(), path, *until)
            })
            .collect();
        let paths: BTreeSet<_> = candidates
            .iter()
            .map(|candidate| candidate.path.as_path())
            .collect();
        let mut nested = BTreeMap::new();
        for &child in &paths {
            for parent in child
                .ancestors()
                .skip(1)
                .filter(|path| paths.contains(path))
            {
                nested
                    .entry(parent.to_owned())
                    .or_insert_with(|| child.to_owned());
            }
        }
        move |workspace| {
            if let Some(child) = nested.get(workspace) {
                return Some(format!("contains managed workspace {}", child.display()));
            }
            let (_, path, until) = active
                .iter()
                .filter(|(root, _, _)| overlaps(workspace, root))
                .max_by_key(|(_, _, until)| until.unwrap_or(u64::MAX))?;
            let mut reason = "kept with `sweep keep`".to_owned();
            if *path != workspace {
                reason.push_str(&format!(" for {}", path.display()));
            }
            if let Some(until) = until {
                reason.push_str(&format!(" until {}", local(*until)));
            }
            Some(reason)
        }
    }
}

/// One cleanup at a time: the hourly run and a manual `sweep clean` must not race.
pub(crate) fn lock(dir: &Path) -> Result<fs::File> {
    let file = lock_file(dir)?;
    file.lock()
        .with_context(|| format!("lock {}", dir.display()))?;
    Ok(file)
}

fn try_lock(dir: &Path) -> Result<Option<fs::File>> {
    use std::fs::TryLockError;

    let file = lock_file(dir)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(error) => Err(error).with_context(|| format!("lock {}", dir.display())),
    }
}

fn lock_file(dir: &Path) -> Result<fs::File> {
    fs::create_dir_all(dir)?;
    Ok(fs::File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("lock"))?)
}

/// What sweep cleans.
#[derive(clap::ValueEnum, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Category {
    /// Scratch folders and worktrees idle for three days.
    Workspaces,
    /// Cargo build directories in workspaces idle for three days, or unused
    /// for three days in busy and held ones.
    Builds,
    /// Desktop Trash entries trashed seven days ago.
    Trash,
    /// Bun staging files, superseded Paru archives, unused pnpm stores and
    /// the npm download cache.
    Caches,
    /// Nix build links older than seven days and `.scratch/` folders
    /// untouched for 30 days, in the primary checkouts under ~/dev. The
    /// folders go only with `sweep clean --only scratch`.
    Scratch,
}

impl Category {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Workspaces => "workspaces",
            Self::Builds => "builds",
            Self::Trash => "trash",
            Self::Caches => "caches",
            Self::Scratch => "scratch",
        }
    }
}

/// Which categories a command covers.
#[derive(clap::Args, Clone, Default)]
pub struct Select {
    /// Only these categories, comma-separated: workspaces, builds, trash,
    /// caches or scratch. The default is all of them, or the host's own default in
    /// SWEEP_ONLY.
    #[arg(
        long,
        env = "SWEEP_ONLY",
        value_delimiter = ',',
        value_name = "CATEGORIES"
    )]
    only: Vec<Category>,
    /// When T3's server is down, check its threads from T3's database
    /// instead of keeping every workspace a thread is bound to. A run or
    /// request T3 never finished still keeps its workspace. A running
    /// server is always asked directly.
    #[arg(long)]
    t3_offline: bool,
}

impl Select {
    fn covers(&self, category: Category) -> bool {
        self.only.is_empty() || self.only.contains(&category)
    }
}

/// Options for the listing, `sweep` or `sweep status`.
#[derive(clap::Args, Clone)]
pub struct List {
    #[command(flatten)]
    select: Select,
    /// Emit a JSON array instead of the human-readable table.
    ///
    /// Paths are relative to HOME. Sizes sum allocated file blocks in bytes;
    /// shared extents can be counted more than once. `due` and `eligible_at`
    /// are estimated RFC 3339 timestamps. Unavailable values are null. Check
    /// stderr for discovery warnings; a listing can be incomplete.
    ///
    /// `category` is workspaces, builds, trash, caches or scratch; `kind`
    /// says what the row is within it. Trash, cache and Nix link rows group
    /// what comes due on one day in one folder.
    ///
    /// States:
    ///   due      Eligible now.
    ///   later    Not idle long enough yet.
    ///   held     Not idle long enough yet, with an issue that would block cleanup.
    ///   blocked  Idle long enough, but needs attention.
    ///   waiting  Kept by an active owner, a lock, or a hold.
    ///   error    Could not check it.
    #[arg(long, verbatim_doc_comment)]
    json: bool,
}

/// Options for `sweep clean`.
#[derive(clap::Args)]
pub struct Clean {
    #[command(flatten)]
    select: Select,
    /// Bring forward what the hourly timer is forecast to remove within this
    /// duration, such as 1d or 3d.
    #[arg(long, value_name = "DURATION")]
    within: Option<String>,
    /// Remove what is older than this instead of the usual retention, such
    /// as 30m, 6hr, 2d or 1d12h; `today` means since local midnight. Needs a
    /// single --only category.
    #[arg(long, value_name = "AGE", conflicts_with = "within")]
    older_than: Option<String>,
    /// Remove without prompting.
    #[arg(short, long)]
    yes: bool,
    /// Show what would go without removing anything.
    #[arg(short = 'n', long, conflicts_with = "yes")]
    dry_run: bool,
}

#[derive(clap::Subcommand)]
pub enum Command {
    /// List what sweep removes, with its estimated time or why it stays.
    ///
    /// Same as `sweep` with no subcommand. The listing shows what the hourly
    /// timer would do; it removes nothing.
    Status(List),
    /// Preview or remove what is due: idle workspaces, build directories of
    /// idle workspaces, old Trash entries and package manager leftovers.
    ///
    /// Without options, apply the hourly timer's retention to every
    /// category. Narrow it with --only, bring forecasts forward with
    /// --within, or set one age for a single category with --older-than:
    ///   sweep clean --dry-run
    ///   sweep clean --within 3d --dry-run
    ///   sweep clean --only workspaces --older-than 1h --dry-run
    ///   sweep clean --only builds,caches
    ///
    /// Retention: workspaces go after 3 idle days and their build
    /// directories after 3 idle days, or after 3 days unused in a busy or
    /// held workspace; Trash entries, Bun staging files and
    /// superseded Paru archives after 7 days; pnpm stores the installed pnpm
    /// does not use and the npm download cache after 30 days unchanged.
    /// Nix build links in a primary checkout under ~/dev go after 7 days.
    /// Folders in its `.scratch/` untouched for 30 days go only when you ask
    /// with `--only scratch`; no other run touches them.
    /// node_modules folders stay: they mostly share extents with the store.
    ///
    /// Sweep looks at workspace directory timestamps, Git activity, and agent
    /// session activity. Editing a file in place may not reset the idle timer.
    /// Cleanup respects active use, running builds, Git worktree locks and
    /// `sweep keep` holds, asks before removing unless you pass --yes, and
    /// rechecks everything before removal.
    ///
    /// Git branches do not have to be merged. Sweep saves recoverable Git work
    /// locally before removing a workspace, or leaves the workspace alone if it
    /// cannot save that work safely. It saves small source files and notes at
    /// plain scratch roots. Ignored files and working-file edits inside a
    /// linked worktree's root `.scratch/` are disposable.
    #[command(verbatim_doc_comment)]
    Clean(Clean),
    /// Hold a workspace in place, or list current holds.
    ///
    /// PATH must exist and be a managed workspace or a file or directory inside
    /// one. A symlink hold protects the link, not its target. Holding a file or
    /// subdirectory protects the whole workspace from both `sweep clean` and
    /// hourly cleanup, except Cargo build directories unused for 3 days. To
    /// protect one of those, hold it or a file in it. Nothing is copied or moved.
    ///
    /// Run `sweep keep` with no PATH to list the held paths and their expiry.
    /// A hold lasts until `sweep unkeep PATH` unless you pass --for. Running
    /// `sweep keep` again for the same path replaces that hold. When a hold
    /// expires, the next cleanup may remove the workspace if it is eligible.
    ///
    /// Agents should use this only when the user explicitly asks to keep an
    /// item. Otherwise, leave temporary artifacts in scratch.
    #[command(
        verbatim_doc_comment,
        after_long_help = "\
Examples:
  sweep keep dev/scratch/my-task/report.md --for 2d
  sweep unkeep dev/scratch/my-task/report.md"
    )]
    Keep {
        /// Path to keep. Relative paths resolve from the current directory first,
        /// then from HOME, as printed by `sweep`.
        path: Option<PathBuf>,
        /// Time before the hold expires, such as 4h, 2d or 1w.
        #[arg(long = "for", value_name = "DURATION", requires = "path")]
        duration: Option<String>,
    },
    /// Release a hold created by `sweep keep`.
    ///
    /// This does not delete files or reset the idle timer. The next cleanup may
    /// remove the workspace if it is otherwise eligible. Releasing a hold on
    /// a workspace does not release separate holds on the files inside it.
    /// This command does not unlock Git worktrees.
    #[command(verbatim_doc_comment)]
    Unkeep {
        /// Use the original path listed by `sweep keep`, even if that file or
        /// directory no longer exists. Relative paths can be based at HOME or
        /// the current directory.
        path: PathBuf,
    },
    /// List saved work and the command to restore each workspace.
    ///
    /// Lists local Git branches, bundles, repository archives and scratch
    /// sources. Drops expired copies after 30 days.
    #[command(verbatim_doc_comment)]
    Wip,
    /// Recover saved work into a new directory without consuming the save.
    ///
    /// Creates detached worktrees for saved edits, or HEAD if there are none.
    /// Scratch sources go at the top level. See `sweep wip` for recovery IDs.
    Restore {
        /// Workspace name, original path, saved branch or recovery ID.
        name: String,
        /// New directory to create (default: ./<workspace>-restored).
        #[arg(long)]
        into: Option<PathBuf>,
    },
    /// The hourly timer's run: `sweep clean --yes` that also notifies about
    /// workspaces that need attention. `--only` leaves out categories a host
    /// handles elsewhere, such as a longer Trash retention.
    #[command(hide = true)]
    Auto(Select),
    /// Show one attention notification and run its buttons; `auto` starts it.
    #[command(hide = true)]
    Notify { request: PathBuf },
}
/// A duration such as `30m`, `1h`, `2d`, `1w` or `1d12h`.
pub(crate) fn parse_duration(text: &str) -> Result<Duration> {
    let text = text.trim().to_ascii_lowercase();
    let mut total = 0u64;
    let mut rest = text.as_str();
    ensure!(!rest.is_empty(), "empty duration");
    while !rest.is_empty() {
        let digits = rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        ensure!(
            digits > 0,
            "{text:?} is not a duration such as 30m, 1h, 2d or 1w"
        );
        let count: u64 = rest[..digits].parse()?;
        rest = rest[digits..].trim_start();
        let letters = rest.len()
            - rest
                .trim_start_matches(|c: char| c.is_ascii_alphabetic())
                .len();
        let seconds = match &rest[..letters] {
            "" => bail!("{text:?} needs a unit: {count}m, {count}h or {count}d"),
            "s" | "sec" | "secs" | "second" | "seconds" => 1,
            "m" | "min" | "mins" | "minute" | "minutes" => 60,
            "h" | "hr" | "hrs" | "hour" | "hours" => 3_600,
            "d" | "day" | "days" => 86_400,
            "w" | "week" | "weeks" => 604_800,
            unit => bail!("unknown unit {unit:?} in {text:?}; use m, h, d or w"),
        };
        total = count
            .checked_mul(seconds)
            .and_then(|part| total.checked_add(part))
            .context("duration too long")?;
        rest = rest[letters..].trim_start();
    }
    Ok(Duration::from_secs(total))
}

/// The cutoff for `sweep clean AGE`.
fn parse_age(text: &str, now: SystemTime) -> Result<SystemTime> {
    if text.trim().eq_ignore_ascii_case("today") {
        let midnight = Local::now()
            .date_naive()
            .and_hms_opt(0, 0, 0)
            .and_then(|time| time.and_local_timezone(Local).earliest())
            .context("no local midnight today")?;
        return Ok(midnight.into());
    }
    now.checked_sub(parse_duration(text)?)
        .context("duration reaches before 1970")
}

fn confirm(question: &str) -> Result<bool> {
    ensure!(
        std::io::stdin().is_terminal(),
        "not asking without a terminal; pass --yes"
    );
    print!("{question} [y/N] ");
    std::io::stdout().flush()?;
    let mut answer = String::new();
    std::io::stdin().lock().read_line(&mut answer)?;
    Ok(matches!(answer.trim(), "y" | "Y" | "yes"))
}

/// Rows for everything `select` covers. `older` replaces the retention of
/// the one category `--older-than` applies to.
fn gather(
    home: &Path,
    select: &Select,
    keeps: &Keeps,
    now: SystemTime,
    older: Option<Duration>,
    cleaning: bool,
) -> Result<Vec<Row>> {
    // Workspace checks, build checks, estimates and sizes share one scan per workspace.
    let _scans = tree_scan::remember();
    let since = |retention: Duration| {
        now.checked_sub(retention)
            .context("age reaches before 1970")
    };
    let mut rows = Vec::new();
    let mut sources = None;
    if select.covers(Category::Workspaces) {
        let cutoff = match older {
            Some(older) => since(older)?,
            None => cutoff(now, RETENTION_DAYS)?,
        };
        let (listed, found) = survey(home, cutoff, keeps, now, select.t3_offline)?;
        sources = Some(listed);
        rows = found;
    }
    if select.covers(Category::Builds) {
        let sources = sources.unwrap_or_else(|| {
            let mut sources = Sources::list(home, select.t3_offline);
            sources.join_t3();
            for failure in &sources.failures {
                eprintln!("warning: {failure}");
            }
            sources
        });
        // A workspace that goes now takes its build directories with it.
        let going: BTreeSet<&Path> = rows
            .iter()
            .filter(|row| matches!(row.what, What::Workspace(_)) && matches!(row.when, When::Now))
            .map(|row| row.path.as_path())
            .collect();
        let found = builds::rows(&sources, keeps, older, now, &going)?;
        rows.extend(found);
    }
    if select.covers(Category::Trash) {
        match trash::items(home, older) {
            Ok(items) => rows.extend(item_rows(&items, now)),
            Err(error) => eprintln!("warning: Trash: {error:#}"),
        }
    }
    if select.covers(Category::Caches) {
        match caches::items(home, caches::Keep(older)) {
            Ok((items, failures)) => {
                rows.extend(item_rows(&items, now));
                for failure in failures {
                    eprintln!("warning: caches: {failure}");
                }
            }
            Err(error) => eprintln!("warning: caches: {error:#}"),
        }
    }
    if select.covers(Category::Scratch) {
        match scratch::items(home, keeps, older) {
            Ok(items) => rows.extend(item_rows(&items, now)),
            Err(error) => eprintln!("warning: Nix build links: {error:#}"),
        }
        // Named alone: SWEEP_ONLY can list it among a host's defaults.
        let view = match (select.only == [Category::Scratch], cleaning) {
            (true, true) => Some(scratch::View::Clean),
            (true, false) => Some(scratch::View::Folders),
            (false, false) => Some(scratch::View::Summary),
            // A general cleanup leaves the folders alone.
            (false, true) => None,
        };
        if let Some(view) = view {
            match scratch::rows(home, keeps, older.unwrap_or(scratch::IDLE), now, view) {
                Ok(found) => rows.extend(found),
                Err(error) => eprintln!("warning: checkout scratch: {error:#}"),
            }
        }
    }
    Ok(rows)
}

fn status(home: &Path, list: &List) -> Result<()> {
    // The listing only reads, so a reader that closes the pipe early
    // (`sweep | head`) can end it quietly, as coreutils do, instead of making
    // println! panic on EPIPE.
    // SAFETY: restores the default disposition; no handler code runs.
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
    let now = SystemTime::now();
    let keeps = Keeps::load(&state_dir(home))?;
    let rows = gather(home, &list.select, &keeps, now, None, false)?;
    let rows = sorted(&rows);
    if list.json {
        println!("{}", serde_json::to_string(&json_rows(&rows, home, now))?);
        return Ok(());
    }
    print_rows(&rows, home, now, false);
    let total = |within: Option<Duration>| {
        let chosen: Vec<_> = rows
            .iter()
            .filter(|row| match within {
                Some(within) => forecast(row, now).is_some_and(|due| due <= now + within),
                None => matches!(row.when, When::Now),
            })
            .collect();
        let bytes: u64 = chosen.iter().filter_map(|row| row.size).sum();
        format!("{} ({})", chosen.len(), human_size(bytes))
    };
    let count = |test: fn(&When) -> bool| rows.iter().filter(|row| test(&row.when)).count();
    println!();
    println!(
        "Goes at the next hourly run: {}. Within a day: {}, 3 days: {}, a week: {}.",
        total(None),
        total(Some(Duration::from_secs(86_400))),
        total(Some(Duration::from_secs(3 * 86_400))),
        total(Some(Duration::from_secs(7 * 86_400))),
    );
    println!("Sizes sum file blocks; shared extents can make actual disk recovery smaller.");
    println!(
        "Needs attention: {}. Waiting on an owner, a lock, `sweep keep` or your review: {}.",
        count(|when| matches!(when, When::Blocked(_) | When::Later { blocker: Some(_) })),
        count(|when| matches!(when, When::Waiting(_))),
    );
    println!(
        "Workspaces go after {RETENTION_DAYS} idle days and their build directories after {} \
         idle days, or {0} days unused in a busy or held workspace; Trash entries and Bun and \
         Paru leftovers after {} days; unused pnpm stores and the npm cache after {} days; \
         Nix build links in checkouts after {} days. Folders in a checkout's .scratch go only \
         with `sweep clean --only scratch`. \
         Preview with `sweep clean --dry-run`, bring forecasts forward with `--within 3d`, \
         narrow either with `--only`. Use `sweep keep PATH` to hold the workspace containing PATH, except its unused build directories.",
        builds::IDLE.as_secs() / 86_400,
        trash::DAYS,
        caches::UNUSED_DAYS,
        scratch::LINK_DAYS,
    );
    Ok(())
}

fn clean(home: &Path, options: &Clean) -> Result<()> {
    let select = &options.select;
    let now = SystemTime::now();
    let deadline = options
        .within
        .as_deref()
        .map(|text| {
            let span = parse_duration(text)?;
            ensure!(!span.is_zero(), "forecast duration must be positive");
            now.checked_add(span).context("forecast duration too long")
        })
        .transpose()?;
    let older = options
        .older_than
        .as_deref()
        .map(|text| {
            ensure!(
                select.only.len() == 1,
                "--older-than sets the age for one category; add --only workspaces, builds, \
                 trash, caches or scratch"
            );
            Ok(now
                .duration_since(parse_age(text, now)?)
                .unwrap_or_default())
        })
        .transpose()?;
    let dir = state_dir(home);
    println!("Checking what can go…");
    if let Some(within) = &options.within {
        println!("Selecting what is forecast to go within {within}.");
    }
    let keeps = Keeps::load(&dir)?;
    let rows = gather(home, select, &keeps, now, older, true)?;
    let (due, excluded): (Vec<_>, Vec<_>) =
        sorted(&rows).into_iter().partition(|row| match deadline {
            Some(deadline) => forecast(row, now).is_some_and(|due| due <= deadline),
            None => matches!(row.when, When::Now),
        });
    // A workspace that goes takes its build directories with it.
    let workspaces: Vec<&Path> = due
        .iter()
        .filter(|row| matches!(row.what, What::Workspace(_)))
        .map(|row| row.path.as_path())
        .collect();
    let due: Vec<&Row> = due
        .into_iter()
        .filter(|row| {
            !matches!(row.what, What::Build)
                || !workspaces
                    .iter()
                    .any(|workspace| row.path.starts_with(workspace))
        })
        .collect();
    for row in &excluded {
        let reason = match &row.when {
            When::Failed(reason) => reason,
            When::Blocked(reason) if deadline.is_none_or(|deadline| next_run(now) <= deadline) => {
                reason
            }
            When::Later {
                blocker: Some(reason),
            } if deadline
                .zip(first_eligible_run(row, now))
                .is_some_and(|(deadline, eligible)| eligible <= deadline) =>
            {
                reason
            }
            _ => continue,
        };
        println!("Kept {}: {reason}", row.path.display());
    }
    if due.is_empty() {
        if deadline.is_some() {
            println!("Nothing in that forecast can go.");
        } else {
            println!("Nothing can go now.");
        }
        return Ok(());
    }
    print_rows(&due, home, now, true);
    let bytes: u64 = due.iter().filter_map(|row| row.size).sum();
    let question = format!(
        "Remove {} ({} in file blocks, including shared blocks)?",
        summary(&due),
        human_size(bytes)
    );
    if options.dry_run {
        println!("\n{question} Not removing: dry run.");
        return Ok(());
    }
    if !options.yes && !confirm(&format!("\n{question}"))? {
        println!("Nothing removed.");
        return Ok(());
    }
    let _lock = if let Some(lock) = try_lock(&dir)? {
        lock
    } else {
        println!("Waiting for the current sweep command to finish…");
        lock(&dir)?
    };
    let keeps = Keeps::load(&dir)?;
    let available_before = available(home);
    // Apply the usual retention as of the last hourly slot in the forecast.
    // Never let activity after the preview count as idle.
    let idle_since = |retention: Duration| -> Result<SystemTime> {
        let reference = deadline.map_or(now, hour_start);
        Ok(reference
            .checked_sub(retention)
            .context("retention reaches before 1970")?
            .min(now))
    };
    let mut failures = Vec::new();
    let workspaces = due
        .iter()
        .filter(|row| matches!(row.what, What::Workspace(_)))
        .map(|row| {
            Ok((
                row.path.clone(),
                row.identity
                    .context("removable workspace has no identity")?,
            ))
        })
        .collect::<Result<BTreeMap<_, _>>>()?;
    if !workspaces.is_empty() {
        println!("Rechecking {} confirmed workspaces…", workspaces.len());
        let retention = older.unwrap_or(Duration::from_secs(RETENTION_DAYS.saturating_mul(86_400)));
        let mut blocked = Vec::new();
        let (_, result) = cleanup(
            home,
            idle_since(retention)?,
            &keeps,
            Some(&workspaces),
            false,
            select.t3_offline,
            &mut blocked,
        );
        for entry in &blocked {
            println!("Kept {}: {}", entry.path.display(), entry.reason);
        }
        failures.extend(result.err().map(|error| format!("{error:#}")));
    }
    let chosen: BTreeSet<PathBuf> = due
        .iter()
        .filter(|row| row.what == What::Build)
        .map(|row| row.path.clone())
        .collect();
    if !chosen.is_empty() {
        let cutoff = idle_since(older.unwrap_or(builds::IDLE))?;
        if let Err(error) = builds::clean(home, &keeps, cutoff, &chosen, select.t3_offline) {
            failures.push(format!("Builds: {error:#}"));
        }
    }
    let limits = limits(&due);
    let limit = |what: What, group: &Path| limits.get(&(what, group.to_owned())).copied();
    if due.iter().any(|row| row.what == What::Trash) {
        match trash::remove(home, older, |trash| limit(What::Trash, trash)) {
            Ok(count) => println!("Removed {count} Trash entries."),
            Err(error) => failures.push(format!("Trash: {error:#}")),
        }
    }
    if due
        .iter()
        .any(|row| row.what.category() == Category::Caches)
    {
        match caches::remove(home, caches::Keep(older), &limit) {
            Ok(lines) => lines.iter().for_each(|line| println!("{line}")),
            Err(error) => failures.push(format!("Caches: {error:#}")),
        }
    }
    if due.iter().any(|row| row.what == What::NixLink) {
        let limit = |checkout: &Path| limit(What::NixLink, checkout);
        if let Err(error) = scratch::remove_links(home, &keeps, older, limit) {
            failures.push(format!("Nix build links: {error:#}"));
        }
    }
    let folders = due
        .iter()
        .filter(|row| row.what == What::Scratch)
        .map(|row| {
            Ok((
                row.path.clone(),
                row.identity.context("removable folder has no identity")?,
            ))
        })
        .collect::<Result<BTreeMap<_, _>>>()?;
    if !folders.is_empty() {
        let cutoff = idle_since(older.unwrap_or(scratch::IDLE))?;
        if let Err(error) = scratch::clean(home, &keeps, cutoff, &folders) {
            failures.push(format!("Checkout scratch: {error:#}"));
        }
    }
    if let (Some(before), Some(after)) = (available_before, available(home))
        && after > before
    {
        println!(
            "Freed {} on {}'s filesystem.",
            human_size(after - before),
            home.display()
        );
    }
    ensure!(failures.is_empty(), "{}", failures.join("\n"));
    Ok(())
}

/// What the chosen rows remove, such as `2 workspaces, 1 build directory`.
fn summary(rows: &[&Row]) -> String {
    let count = |category: Category| {
        rows.iter()
            .filter(|row| row.what.category() == category)
            .count()
    };
    let counted = |count: usize, one: &str, many: &str| {
        (count > 0).then(|| format!("{count} {}", if count == 1 { one } else { many }))
    };
    [
        counted(count(Category::Workspaces), "workspace", "workspaces"),
        counted(
            count(Category::Builds),
            "build directory",
            "build directories",
        ),
        (count(Category::Trash) > 0).then(|| "old Trash entries".to_owned()),
        (count(Category::Caches) > 0).then(|| "package cache leftovers".to_owned()),
        rows.iter()
            .any(|row| row.what == What::NixLink)
            .then(|| "old Nix build links".to_owned()),
        counted(
            rows.iter().filter(|row| row.what == What::Scratch).count(),
            "checkout scratch folder",
            "checkout scratch folders",
        ),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(", ")
}

/// Space available to this user on the filesystem holding `path`, after the
/// filesystem commits pending frees.
fn available(path: &Path) -> Option<u64> {
    use std::os::unix::{ffi::OsStrExt, io::AsRawFd};
    let file = fs::File::open(path).ok()?;
    // SAFETY: the descriptor stays open for the call. Btrfs frees deleted
    // extents only when the transaction commits; syncfs commits it.
    unsafe { libc::syncfs(file.as_raw_fd()) };
    let path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: `path` is NUL-terminated and statvfs fills `stat` on success.
    if unsafe { libc::statvfs(path.as_ptr(), stat.as_mut_ptr()) } != 0 {
        return None;
    }
    // SAFETY: statvfs succeeded.
    let stat = unsafe { stat.assume_init() };
    Some(stat.f_bavail.saturating_mul(stat.f_frsize))
}

fn keep(home: &Path, path: Option<&Path>, duration: Option<&str>) -> Result<()> {
    let dir = state_dir(home);
    let _lock = lock(&dir)?;
    let mut keeps = Keeps::load(&dir)?;
    let Some(path) = path else {
        keeps.drop_expired(SystemTime::now());
        if keeps.0.is_empty() {
            println!("Nothing is kept. `git worktree lock` also keeps a worktree.");
        }
        for (path, until) in &keeps.0 {
            let until = until.map_or("until `sweep unkeep`".into(), |until| {
                format!("until {}", local(until))
            });
            println!("{}  {until}", relative(path, home));
        }
        return Ok(());
    };
    let mut path = input_paths(home, path)
        .filter_map(|path| entry_path(&path).ok())
        .find(|path| path.symlink_metadata().is_ok())
        .with_context(|| format!("find {}", path.display()))?;
    let (mut candidates, mut failures) = discover(home);
    let mut widened = false;
    if protection_root(&path, &candidates).is_none() {
        match scratch::candidates(home, &candidates) {
            Ok(found) => {
                // Only scratch cleanup knows these folders. Holding the folder
                // itself also covers the worktrees in it everywhere else.
                if let Some(folder) = protection_root(&path, &found) {
                    widened = folder != path;
                    path = folder.to_owned();
                }
                candidates.extend(found);
            }
            Err(error) => failures.push(format!("checkout scratch: {error:#}")),
        }
    }
    let Some(root) = protection_root(&path, &candidates) else {
        ensure!(
            failures.is_empty(),
            "could not check where to hold {}:\n{}",
            path.display(),
            failures.join("\n")
        );
        bail!("{} is not in a workspace managed by sweep", path.display());
    };
    let now = SystemTime::now();
    let until = duration
        .map(|text| {
            let span = parse_duration(text)?;
            ensure!(!span.is_zero(), "hold duration must be positive");
            unix(now)
                .checked_add(span.as_secs())
                .filter(|&until| until <= DateTime::<chrono::Utc>::MAX_UTC.timestamp() as u64)
                .context("hold duration too long")
        })
        .transpose()?;
    let until = match keeps.0.get(&path) {
        // Holds on several files in the folder share its entry: the longest wins.
        Some(held) if widened => held.zip(until).map(|(held, until)| held.max(until)),
        _ => until,
    };
    keeps.0.insert(path.clone(), until);
    keeps.save(&dir, now)?;
    match until {
        Some(until) => println!("Keeping {} until {}.", relative(&path, home), local(until)),
        None => println!("Keeping {} until `sweep unkeep`.", relative(&path, home)),
    }
    if root != path {
        println!("Holding workspace {}.", relative(root, home));
    }
    Ok(())
}

fn wip(home: &Path, restore: Option<(&str, Option<PathBuf>)>) -> Result<()> {
    let now = salvage::now();
    let dir = state_dir(home);
    let _lock = lock(&dir)?;
    let file = dir.join("saved.json");
    let mut saved: Vec<Saved> = load_json(&file)?;
    if let Some((name, into)) = restore {
        saved.retain(|entry| !entry.expired(now));
        return restore::run(home, &saved, name, into);
    }
    let saved = salvage::expire(saved, now);
    store_json(&file, &saved)?;
    if saved.is_empty() {
        println!("No saved work.");
        return Ok(());
    }
    for entry in restore::groups(&saved) {
        let age = Duration::from_secs(now.saturating_sub(entry.at));
        let left =
            Duration::from_secs((entry.at + salvage::KEEP_SAVED_DAYS * 86_400).saturating_sub(now));
        println!(
            "{}  (saved {} ago, dropped in {})",
            relative(entry.workspace, home),
            human_span(age),
            human_span(left)
        );
        println!("    sweep restore {}", entry.id);
        for place in entry.places {
            match place {
                Place::Branch { repo, branch, .. } => {
                    println!("    {branch} in {}", relative(repo, home))
                }
                Place::Bundle { file, base, .. } => {
                    println!("    Bundle: {}", file.display());
                    if let Some(base) = base {
                        println!(
                            "    Needs the history in {} to restore",
                            relative(base.checkout(), home)
                        );
                    }
                }
                Place::ShallowArchive { file } => {
                    println!("    Shallow history: {}", file.display())
                }
                Place::PartialArchive { file } => {
                    println!("    Partial history: {}", file.display())
                }
                Place::Scratch { file, count } => {
                    println!("    Scratch files ({count}): {}", file.display())
                }
                Place::Orphan { file, checkout, .. } => println!(
                    "    Files of {}, without Git history: {}",
                    relative(checkout, home),
                    file.display()
                ),
            }
        }
    }
    Ok(())
}

fn unkeep(home: &Path, path: &Path) -> Result<()> {
    let dir = state_dir(home);
    let _lock = lock(&dir)?;
    let mut keeps = Keeps::load(&dir)?;
    // A deleted file may still have a hold. Accept paths from the current
    // directory and the paths relative to HOME that `sweep keep` lists.
    let path = input_paths(home, path)
        .find_map(|path| {
            entry_path(&path)
                .ok()
                .into_iter()
                .chain(std::path::absolute(path).ok())
                .find(|path| keeps.0.remove(path).is_some())
        })
        .with_context(|| format!("{} is not kept with `sweep keep`", path.display()))?;
    keeps.save(&dir, SystemTime::now())?;
    println!("Removed the hold on {}.", relative(&path, home));
    Ok(())
}

pub fn run(command: Option<Command>, list: List) -> Result<()> {
    let home = fs::canonicalize(std::env::var_os("HOME").context("HOME is unset")?)?;
    match command.unwrap_or(Command::Status(list)) {
        Command::Status(list) => status(&home, &list),
        Command::Clean(options) => clean(&home, &options),
        Command::Keep { path, duration } => keep(&home, path.as_deref(), duration.as_deref()),
        Command::Unkeep { path } => unkeep(&home, &path),
        Command::Wip => wip(&home, None),
        Command::Restore { name, into } => wip(&home, Some((&name, into))),
        Command::Auto(select) => auto(&home, &select),
        Command::Notify { request } => attention::wait(&request),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mounted_task_scratch_respects_trash_and_the_managed_t3_blocker() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let home = tmp.path();
        for folder in ["task", ".Trash", ".Trash-1000", "lost+found"] {
            fs::create_dir_all(home.join("dev/scratch").join(folder))?;
        }
        let base = home.join(".t3");
        let marker = home.join("marker");
        std::os::unix::fs::symlink(&marker, &base)?;
        assert!(Sources::t3_present(&base).is_err());
        fs::write(&marker, "unexpected file")?;
        assert!(Sources::t3_present(&base).is_err());
        fs::write(&marker, include_bytes!("sweep/t3-disabled.txt"))?;
        assert!(!Sources::t3_present(&base)?);
        let (found, errors) = discover(home);
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].path, home.join("dev/scratch/task"));
        Ok(())
    }

    #[test]
    fn durations_need_units() -> Result<()> {
        assert_eq!(parse_duration("30m")?, Duration::from_secs(1_800));
        assert_eq!(parse_duration("1h")?, Duration::from_secs(3_600));
        assert_eq!(parse_duration("1d12h")?, Duration::from_secs(129_600));
        assert_eq!(parse_duration("2 weeks")?, Duration::from_secs(1_209_600));
        for text in ["40", "", "h", "3x", "-1d"] {
            assert!(parse_duration(text).is_err(), "accepted {text:?}");
        }
        let now = SystemTime::now();
        assert!(parse_age("today", now)? <= now);
        Ok(())
    }

    #[test]
    fn keeps_expire() {
        let now = SystemTime::now();
        let mut keeps = Keeps::default();
        keeps.0.insert("/forever".into(), None);
        keeps.0.insert("/later".into(), Some(unix(now) + 3_600));
        keeps.0.insert("/expired".into(), Some(unix(now) - 1));
        let held = keeps.holds(&[], now);
        assert!(held(Path::new("/forever")).is_some());
        assert!(held(Path::new("/later")).unwrap().contains("until"));
        assert!(held(Path::new("/expired")).is_none());
        assert!(held(Path::new("/other")).is_none());
    }

    #[test]
    fn file_hold_protects_nested_removal_units() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let outer = temp.path().canonicalize()?.join("outer");
        let nested = outer.join("nested");
        fs::create_dir_all(&nested)?;
        let mut candidates = worktree_prune::folder_candidates(Kind::TaskScratch, temp.path(), 1)?;
        candidates.extend(worktree_prune::folder_candidates(
            Kind::TaskScratch,
            &outer,
            1,
        )?);
        let keeps = Keeps(BTreeMap::from([(outer.join("report.txt"), None)]));
        let held = keeps.holds(&candidates, SystemTime::now());
        assert!(held(&outer).is_some());
        assert!(held(&nested).is_some());
        assert!(held(&outer.with_file_name("outer-other")).is_none());
        Ok(())
    }
}
