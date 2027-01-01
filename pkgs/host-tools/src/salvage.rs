//! Saving what a workspace still holds before the cleanup removes it, and the
//! upkeep of what was saved. Uncommitted changes become a local
//! `sweep/wip/...` branch that is never pushed; a nested clone with unsaved
//! work becomes a Git bundle or a verified repository archive. Edits that
//! already match the default branch landed some other way and need no saving.
pub(crate) mod orphan;
pub(crate) mod scratch;

use crate::{util, worktree_prune::blocked};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fs,
    io::Write as _,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::OnceLock,
    time::{SystemTime, UNIX_EPOCH},
};

/// Uncommitted files larger than this in total stay with the user rather
/// than go into Git.
pub(crate) const SAVE_LIMIT: u64 = 100 << 20;
/// Saved work is dropped this long after its workspace went.
pub(crate) const KEEP_SAVED_DAYS: u64 = 30;
/// A removed worktree's branch is forgotten if it is not merged by then.
const WATCH_BRANCH_DAYS: u64 = 60;
const DAY: u64 = 86_400;

/// What to save from a checkout before its workspace goes. Branches come
/// before repository recovery, so it carries the WIP branches made there.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Save {
    /// Commit the checkout's uncommitted state, or only its HEAD, to a
    /// `sweep/wip/` branch of `repo`.
    Wip {
        checkout: PathBuf,
        repo: PathBuf,
        dirty: bool,
    },
    /// Save every ref of a repository that goes with the workspace.
    Repository { repo: PathBuf },
    /// Also watch an empty selection for new files during a long Git save.
    Scratch(scratch::Files),
    /// Archive the files of a checkout whose Git registration is gone.
    Orphan {
        checkout: PathBuf,
        files: orphan::Files,
    },
}

/// Where recovery files go, and what saved commits note about their workspace.
pub(crate) struct Store<'a> {
    pub(crate) bundles: &'a Path,
    pub(crate) note: String,
    pub(crate) index: &'a Path,
    /// Primary checkouts whose history a saved repository can leave out.
    pub(crate) checkouts: &'a [PathBuf],
}

impl Store<'_> {
    fn record(&self, saved: Saved) -> Result<()> {
        let mut entries: Vec<Saved> = util::load_json(self.index)?;
        entries.push(saved);
        util::store_json(self.index, &entries)?;
        fs::File::open(
            self.index
                .parent()
                .context("recovery index has no directory")?,
        )?
        .sync_all()?;
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum Place {
    Branch {
        repo: PathBuf,
        branch: String,
        commit: String,
    },
    Bundle {
        file: PathBuf,
        #[serde(default)]
        links: RefLinks,
        #[serde(default)]
        stash: Vec<StashEntry>,
        /// Set when the bundle leaves out history a checkout has.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        base: Option<Base>,
    },
    ShallowArchive {
        file: PathBuf,
    },
    PartialArchive {
        file: PathBuf,
    },
    Scratch {
        file: PathBuf,
        count: usize,
    },
    Orphan {
        file: PathBuf,
        checkout: PathBuf,
        sha256: String,
    },
}

/// History a bundle leaves out because a primary checkout's default branch
/// has it. Git drops refs to that history from the bundle, so `tips` lists
/// every ref.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Base {
    checkout: PathBuf,
    commit: String,
    tips: BTreeMap<String, String>,
}

impl Base {
    pub(crate) fn checkout(&self) -> &Path {
        &self.checkout
    }
}

/// Bundle headers store object IDs; these commands restore ref relationships.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RefLinks {
    symbolic: Vec<(String, String)>,
    detached_head: Option<String>,
}

impl RefLinks {
    pub(crate) fn restore(&self, repo: &Path, stash: &[StashEntry]) -> Result<()> {
        for (name, target) in &self.symbolic {
            git(repo, &["symbolic-ref", "--", name, target])?;
        }
        if let Some(head) = &self.detached_head {
            git(repo, &["update-ref", "--no-deref", "HEAD", head])?;
        }
        for (index, entry) in stash.iter().enumerate() {
            let previous = &stash[index.saturating_sub(1)].commit;
            git(
                repo,
                &[
                    "-c",
                    "user.name=sweep",
                    "-c",
                    "user.email=sweep@localhost",
                    "reflog",
                    "write",
                    "--",
                    "refs/stash",
                    previous,
                    &entry.commit,
                    &entry.message,
                ],
            )?;
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct StashEntry {
    commit: String,
    message: String,
}

/// Work saved from a removed workspace.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Saved {
    pub(crate) at: u64,
    /// Distinguish repeated saves of the same workspace within a second.
    #[serde(default)]
    pub(crate) nanos: u32,
    pub(crate) workspace: PathBuf,
    pub(crate) place: Place,
}

impl Saved {
    pub(crate) fn expired(&self, now: u64) -> bool {
        now.saturating_sub(self.at) > KEEP_SAVED_DAYS * DAY
    }
}

/// A removed worktree's branch, deleted once the default branch contains it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Watched {
    pub(crate) at: u64,
    pub(crate) repo: PathBuf,
    pub(crate) branch: String,
    pub(crate) tip: String,
}

pub(crate) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

fn unbound_git() -> Command {
    let mut command = Command::new("git");
    // Git's `rev-parse --local-env-vars` lists settings for the calling
    // repository. Sweep targets other repositories, and a recovery must
    // import and verify objects using its own storage.
    for key in [
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_CONFIG",
        "GIT_CONFIG_PARAMETERS",
        "GIT_CONFIG_COUNT",
        "GIT_OBJECT_DIRECTORY",
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_IMPLICIT_WORK_TREE",
        "GIT_GRAFT_FILE",
        "GIT_INDEX_FILE",
        "GIT_NO_REPLACE_OBJECTS",
        "GIT_REPLACE_REF_BASE",
        "GIT_PREFIX",
        "GIT_SHALLOW_FILE",
        "GIT_COMMON_DIR",
    ] {
        command.env_remove(key);
    }
    // Cleanup and preview must not contact a partial clone's remote.
    command
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_LFS_SKIP_SMUDGE", "1");
    command
}

/// Git in `cwd` that never refreshes an index: a nested repository's index
/// lives in the candidate, and rewriting it would look like activity.
pub(crate) fn command(cwd: &Path) -> Command {
    let mut command = unbound_git();
    command
        .args(["--no-optional-locks", "-c", "core.fsmonitor=false", "-C"])
        .arg(cwd);
    command
}

// Recovery reads a Git directory directly, including submodule metadata
// whose configured working directory no longer exists.
pub(crate) fn repository_command(repo: &Path) -> Command {
    let mut command = command(repo);
    command.args(["--git-dir=.", "--work-tree=."]);
    command
}

fn run(command: &mut Command) -> Result<String> {
    Ok(String::from_utf8(util::command_output(command)?)?
        .trim_end()
        .to_owned())
}

pub(crate) fn git(cwd: &Path, args: &[&str]) -> Result<String> {
    run(command(cwd).args(args))
}

fn succeeds(cwd: &Path, args: &[&str]) -> bool {
    command(cwd)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// The remote default branch, such as `origin/main`.
pub(crate) fn default_ref(checkout: &Path) -> Option<String> {
    if let Ok(head) = git(checkout, &["rev-parse", "--abbrev-ref", "origin/HEAD"])
        && head != "origin/HEAD"
    {
        return Some(head);
    }
    ["origin/main", "origin/master"]
        .into_iter()
        .find(|name| {
            succeeds(
                checkout,
                &[
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    &format!("refs/remotes/{name}"),
                ],
            )
        })
        .map(str::to_owned)
}

/// Whether every changed path already holds what the default branch has.
fn landed(checkout: &Path, paths: &[PathBuf]) -> Result<bool> {
    let Some(base) = default_ref(checkout) else {
        return Ok(false);
    };
    let mut present = Vec::new();
    for path in paths {
        match checkout.join(path).symlink_metadata() {
            Ok(info) if info.is_file() => present.push(path),
            // Directories (nested repositories) and symlinks: compare nothing.
            Ok(_) => return Ok(false),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    let mut on_base = BTreeMap::new();
    for chunk in paths.chunks(256) {
        let output = util::command_output(
            command(checkout)
                .args(["ls-tree", "-z", "--full-tree", &base, "--"])
                .args(chunk),
        )?;
        for record in output.split(|&byte| byte == 0).filter(|r| !r.is_empty()) {
            let (meta, path) = record
                .iter()
                .position(|&byte| byte == b'\t')
                .map(|tab| record.split_at(tab))
                .context("invalid ls-tree output")?;
            let fields: Vec<_> = meta.split(|&byte| byte == b' ').collect();
            if fields.get(1) != Some(&&b"blob"[..]) {
                return Ok(false);
            }
            on_base.insert(
                PathBuf::from(OsStr::from_bytes(&path[1..])),
                String::from_utf8_lossy(fields[2]).into_owned(),
            );
        }
    }
    let mut child = command(checkout)
        .args(["hash-object", "--stdin-paths"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut input = Vec::new();
    for path in &present {
        input.extend_from_slice(path.as_os_str().as_bytes());
        input.push(b'\n');
    }
    child
        .stdin
        .take()
        .context("hash-object stdin")?
        .write_all(&input)?;
    let output = child.wait_with_output()?;
    ensure!(output.status.success(), "git hash-object failed");
    let hashes: Vec<_> = String::from_utf8(output.stdout)?
        .lines()
        .map(str::to_owned)
        .collect();
    ensure!(
        hashes.len() == present.len(),
        "git hash-object skipped paths"
    );
    for path in paths {
        let mine = present
            .iter()
            .position(|candidate| *candidate == path)
            .map(|index| &hashes[index]);
        if mine != on_base.get(path) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// What saving a checkout's uncommitted `paths` takes: nothing when they
/// already landed, else a WIP branch of `repo`. Too much stays with the user.
pub(crate) fn plan_dirty(checkout: &Path, paths: &[PathBuf], repo: &Path) -> Result<Option<Save>> {
    // A Git commit records an LFS pointer, not the contents of the edited file.
    for chunk in paths.chunks(256) {
        let attrs = util::command_output(
            command(checkout)
                .args(["check-attr", "-z", "filter", "--"])
                .args(chunk),
        )?;
        if attrs
            .split(|&c| c == 0)
            .skip(2)
            .step_by(3)
            .any(|filter| filter == b"lfs")
        {
            return Err(blocked(format!(
                "{} has Git LFS changes that Sweep cannot archive",
                checkout.display()
            )));
        }
    }
    if landed(checkout, paths)? {
        return Ok(None);
    }
    let bytes: u64 = paths
        .iter()
        .filter_map(|path| checkout.join(path).symlink_metadata().ok())
        .filter(|info| info.is_file())
        .map(|info| info.len())
        .sum();
    if bytes > SAVE_LIMIT {
        return Err(blocked(format!(
            "{} has {} MiB of uncommitted files, too much to save in Git",
            checkout.display(),
            bytes >> 20
        )));
    }
    Ok(Some(Save::Wip {
        checkout: checkout.to_owned(),
        repo: repo.to_owned(),
        dirty: true,
    }))
}

fn slug(path: &Path) -> String {
    let name = path
        .file_name()
        .map(OsStr::to_string_lossy)
        .unwrap_or_default();
    let slug: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let slug = slug.trim_matches('-');
    if slug.is_empty() {
        "workspace".into()
    } else {
        slug.into()
    }
}

fn label(workspace: &Path, checkout: &Path) -> String {
    let date = chrono::Local::now().format("%Y-%m-%d");
    if checkout == workspace {
        format!("{date}-{}", slug(workspace))
    } else {
        format!("{date}-{}-{}", slug(workspace), slug(checkout))
    }
}

/// Commit a checkout's state through a scratch index, leaving its own index,
/// branch and files alone, then point a new `sweep/wip/` branch at it.
fn save_wip(
    workspace: &Path,
    checkout: &Path,
    dirty: bool,
    note: &str,
    discard_scratch: bool,
) -> Result<(String, String)> {
    let head = git(checkout, &["rev-parse", "--verify", "--quiet", "HEAD"]).ok();
    let commit = if dirty {
        let scratch = tempfile::tempdir()?;
        let index = scratch.path().join("index");
        let indexed =
            |args: &[&str]| run(command(checkout).env("GIT_INDEX_FILE", &index).args(args));
        match &head {
            Some(head) => indexed(&["read-tree", head])?,
            None => indexed(&["read-tree", "--empty"])?,
        };
        // A linked worktree's root .scratch is disposable even if Git
        // would stage it. A nested checkout is still saved in full. `git add`
        // fails on a literal exclude naming an ignored path, and a global
        // ignore of .scratch is common, so the excludes are globs.
        indexed(if discard_scratch {
            &[
                "add",
                "--all",
                "--",
                ".",
                ":(top,exclude,glob).scratc[h]",
                ":(top,exclude,glob).scratc[h]/**",
            ]
        } else {
            &["add", "--all", "--", "."]
        })?;
        let tree = indexed(&["write-tree"])?;
        let message = format!(
            "WIP saved by sweep before removing {}\n\nCheckout: {}\n{note}",
            workspace.display(),
            checkout.display()
        );
        let mut commit = command(checkout);
        commit
            .args(["commit-tree", "--no-gpg-sign", &tree, "-m", &message])
            .envs([
                ("GIT_AUTHOR_NAME", "sweep"),
                ("GIT_AUTHOR_EMAIL", "sweep@localhost"),
                ("GIT_COMMITTER_NAME", "sweep"),
                ("GIT_COMMITTER_EMAIL", "sweep@localhost"),
            ]);
        if let Some(head) = &head {
            commit.args(["-p", head]);
        }
        run(&mut commit)?
    } else {
        head.context("a checkout without commits has nothing to keep")?
    };
    let base = format!("sweep/wip/{}", label(workspace, checkout));
    let mut branch = base.clone();
    let mut number = 2;
    while succeeds(
        checkout,
        &[
            "show-ref",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}"),
        ],
    ) {
        branch = format!("{base}-{number}");
        number += 1;
    }
    git(
        checkout,
        &["update-ref", &format!("refs/heads/{branch}"), &commit, ""],
    )?;
    Ok((branch, commit))
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Refs {
    tips: BTreeMap<Vec<u8>, String>,
    links: RefLinks,
    stash: Vec<StashEntry>,
    shallow: Option<Vec<u8>>,
}

impl Refs {
    pub(crate) fn is_empty(&self) -> bool {
        self.tips.is_empty() && self.stash.is_empty()
    }

    pub(crate) fn has_head(&self) -> bool {
        self.tips.contains_key(b"HEAD".as_slice())
    }

    pub(crate) fn wip(&self) -> impl Iterator<Item = (&[u8], &str)> {
        self.tips
            .iter()
            .filter(|(name, _)| name.starts_with(b"refs/heads/sweep/wip/"))
            .map(|(name, oid)| (name.as_slice(), oid.as_str()))
    }
}

pub(crate) fn refs(repo: &Path) -> Result<Refs> {
    let output = repository_command(repo)
        .args(["show-ref", "--head"])
        .output()?;
    let no_refs =
        output.status.code() == Some(1) && output.stdout.is_empty() && output.stderr.is_empty();
    ensure!(
        no_refs || (output.status.success() && output.stderr.is_empty()),
        "read refs of {}: {}: {}",
        repo.display(),
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    // Read symbolic refs independently because two branches can have the same
    // object ID. Follow each link only one hop, including an unborn HEAD.
    let listed = util::command_output(
        repository_command(repo).args(["for-each-ref", "--format=%(symref)%00%(refname)"]),
    )?;
    let mut symbolic = Vec::new();
    for record in listed
        .split(|&byte| byte == b'\n')
        .filter(|record| !record.is_empty())
    {
        let sep = record
            .iter()
            .position(|&byte| byte == 0)
            .context("invalid ref listing")?;
        if sep != 0 {
            let name = std::str::from_utf8(&record[sep + 1..])?;
            let target =
                run(repository_command(repo).args(["symbolic-ref", "--no-recurse", "--", name]))?;
            symbolic.push((name.to_owned(), target));
        }
    }
    let head = repository_command(repo)
        .args(["symbolic-ref", "--quiet", "--no-recurse", "HEAD"])
        .output()?;
    let detached_head = if head.status.success() && head.stderr.is_empty() {
        symbolic.push((
            "HEAD".into(),
            String::from_utf8(head.stdout)?.trim_end().into(),
        ));
        None
    } else {
        ensure!(
            head.status.code() == Some(1) && head.stderr.is_empty(),
            "cannot read HEAD of {}",
            repo.display()
        );
        Some(run(repository_command(repo).args([
            "rev-parse",
            "--verify",
            "HEAD",
        ]))?)
    };
    symbolic.sort();
    let tips = output
        .stdout
        .split(|&byte| byte == b'\n')
        .filter(|line| !line.is_empty())
        .map(|line| {
            let split = line
                .iter()
                .position(|&b| b == b' ')
                .context("invalid ref tip")?;
            Ok((
                line[split + 1..].to_vec(),
                std::str::from_utf8(&line[..split])?.to_owned(),
            ))
        })
        .collect::<Result<_>>()?;
    let path = repo.join("shallow");
    let shallow = match fs::read(&path) {
        Ok(contents) => Some(contents),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
    };
    Ok(Refs {
        tips,
        links: RefLinks {
            symbolic,
            detached_head,
        },
        stash: stash_history(repo)?,
        shallow,
    })
}

fn stash_history(repo: &Path) -> Result<Vec<StashEntry>> {
    match run(repository_command(repo).args(["rev-parse", "--show-ref-format"]))?.as_str() {
        "files" => file_stashes(repo),
        "reftable" => reftable_stashes(repo),
        format => anyhow::bail!("unknown ref storage format {format} in {}", repo.display()),
    }
}

fn file_stashes(repo: &Path) -> Result<Vec<StashEntry>> {
    // Git's reflog listing can succeed with no output when opening the log fails.
    let path = repo.join("logs/refs/stash");
    for (name, directory) in [
        ("logs", true),
        ("logs/refs", true),
        ("logs/refs/stash", false),
    ] {
        let entry = repo.join(name);
        match entry.symlink_metadata() {
            Ok(info) => ensure!(
                if directory {
                    info.is_dir()
                } else {
                    info.is_file()
                },
                "unexpected stash reflog path {}",
                entry.display()
            ),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => {
                return Err(error).with_context(|| format!("inspect {}", entry.display()));
            }
        }
    }
    let log = fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
    log.split_inclusive('\n')
        .map(|line| {
            let line = line
                .strip_suffix('\n')
                .context("incomplete stash reflog entry")?;
            let (header, message) = line.split_once('\t').unwrap_or((line, ""));
            let (old, rest) = header
                .split_once(' ')
                .context("invalid stash reflog entry")?;
            let (commit, identity) = rest.split_once(' ').context("invalid stash reflog entry")?;
            ensure!(
                matches!(commit.len(), 40 | 64)
                    && old.len() == commit.len()
                    && old
                        .bytes()
                        .chain(commit.bytes())
                        .all(|byte| byte.is_ascii_hexdigit())
                    && identity.contains("> "),
                "invalid stash reflog entry in {}",
                path.display()
            );
            Ok(StashEntry {
                commit: commit.into(),
                message: message.into(),
            })
        })
        .collect()
}

fn reftable_stashes(repo: &Path) -> Result<Vec<StashEntry>> {
    // Open each table explicitly before trusting Git's reading of the stack.
    // The ref backend can omit data in tables that it cannot open.
    let tables = repo.join("reftable");
    let list = fs::read_to_string(tables.join("tables.list"))?;
    for table in list.lines() {
        ensure!(
            table.ends_with(".ref") && !table.contains('/'),
            "invalid reftable name"
        );
        fs::File::open(tables.join(table)).with_context(|| format!("read ref table {table}"))?;
    }
    util::command_output(repository_command(repo).args(["refs", "verify", "--strict"]))?;
    // Unlike `reflog exists`, `reflog list` traverses the log records and
    // returns an error if Git cannot read a log block.
    let logs = repository_command(repo).args(["reflog", "list"]).output()?;
    ensure!(
        logs.status.success() && logs.stderr.is_empty(),
        "list reflogs of {}: {}: {}",
        repo.display(),
        logs.status,
        String::from_utf8_lossy(&logs.stderr)
    );
    if !logs
        .stdout
        .split(|&byte| byte == b'\n')
        .any(|name| name == b"refs/stash")
    {
        return Ok(Vec::new());
    }
    let entries = repository_command(repo)
        .args([
            "reflog",
            "show",
            "--no-show-signature",
            "--format=%H%x00%gs",
            "-z",
            "refs/stash",
        ])
        .output()?;
    ensure!(
        entries.status.success() && entries.stderr.is_empty(),
        "read stash reflog of {}: {}: {}",
        repo.display(),
        entries.status,
        String::from_utf8_lossy(&entries.stderr)
    );
    let entries = String::from_utf8(entries.stdout)?;
    let records = entries
        .strip_suffix('\0')
        .context("empty or incomplete stash reflog")?;
    let mut fields = records.split('\0');
    let mut stash = Vec::new();
    while let Some(commit) = fields.next() {
        let message = fields.next().context("missing stash reflog message")?;
        stash.push(StashEntry {
            commit: commit.into(),
            message: message.into(),
        });
    }
    stash.reverse();
    Ok(stash)
}

fn check_connectivity(repo: &Path) -> Result<()> {
    let output = repository_command(repo)
        .args(["fsck", "--connectivity-only", "--no-dangling"])
        .output()
        .with_context(|| format!("verify refs of {}", repo.display()))?;
    ensure!(
        output.status.success(),
        "verify refs of {}: {}: {}{}",
        repo.display(),
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

pub(crate) fn verified_refs(repo: &Path) -> Result<Refs> {
    // Ref and reflog listings can omit entries pointing to missing objects.
    check_connectivity(repo)?;
    refs(repo)
}

/// Only promised blobs may be absent. Preserve the exact boundary, including
/// older stashes, so a recovery cannot silently drop a locally available blob.
fn missing_blobs(repo: &Path) -> Result<BTreeSet<String>> {
    let config = repository_command(repo)
        .args([
            "config",
            "--name-only",
            "--get-regexp",
            r"^(extensions\.partialclone|remote\..*\.promisor)$",
        ])
        .output()?;
    if config.status.code() == Some(1) && config.stdout.is_empty() && config.stderr.is_empty() {
        return Ok(BTreeSet::new());
    }
    ensure!(
        config.status.success(),
        "read partial-clone configuration: {}",
        String::from_utf8_lossy(&config.stderr)
    );
    let stash = stash_history(repo)?;
    let walk = |mode: &str| {
        let mut cmd = repository_command(repo);
        cmd.env("GIT_NO_REPLACE_OBJECTS", "1")
            .args([
                "rev-list",
                "--objects",
                "--no-object-names",
                "--single-worktree",
                "--all",
                "--quiet",
                mode,
            ])
            .args(stash.iter().map(|entry| &entry.commit));
        cmd
    };
    util::command_output(&mut walk("--missing=allow-promisor"))
        .context("partial clone has missing objects that Git cannot verify as promised")?;
    let mut missing = BTreeSet::new();
    // With --quiet, Git emits only missing records, not the entire history.
    let records = util::command_output(&mut walk("--missing=print-info"))?;
    for line in records
        .split(|&c| c == b'\n')
        .filter(|line| !line.is_empty())
    {
        let record = line
            .strip_prefix(b"?")
            .context("unknown missing-object record")?;
        ensure!(
            record.ends_with(b" type=blob"),
            "partial clone has a missing tree or unknown object"
        );
        let oid = record.split(|&c| c == b' ').next().unwrap();
        missing.insert(std::str::from_utf8(oid)?.to_owned());
    }
    Ok(missing)
}

pub(crate) fn check_recovery_objects(repo: &Path) -> Result<()> {
    check_lfs_store(repo)?;
    if !missing_blobs(repo)?.is_empty() {
        check_wip_trees(repo, &refs(repo)?)?;
    }
    Ok(())
}

fn check_lfs_config(admin: &Path) -> Result<()> {
    let storage = repository_command(admin)
        .args(["config", "--get", "lfs.storage"])
        .output()?;
    ensure!(
        storage.status.code() == Some(1) && storage.stderr.is_empty(),
        "cannot verify Git LFS storage for {}: {}",
        admin.display(),
        if storage.status.success() {
            "custom lfs.storage".into()
        } else {
            String::from_utf8_lossy(&storage.stderr)
        }
    );
    Ok(())
}

fn check_lfs_store(repo: &Path) -> Result<()> {
    check_lfs_config(repo)?;
    // A linked worktree can override lfs.storage even on a clean branch.
    // Read through Git so conditional includes and config.worktree apply.
    let worktrees = repo.join("worktrees");
    if worktrees.try_exists()? {
        for entry in fs::read_dir(worktrees)? {
            check_lfs_config(&entry?.path())?;
        }
    }
    let objects = repo.join("lfs/objects");
    ensure!(
        !objects.try_exists()? || fs::read_dir(objects)?.next().is_none(),
        "local Git LFS objects cannot be verified in a Git archive"
    );
    Ok(())
}

fn check_wip_trees(repo: &Path, refs: &Refs) -> Result<()> {
    for (name, oid) in refs.wip() {
        ensure!(
            tree_available(repo, oid)?,
            "WIP {} needs a missing blob",
            String::from_utf8_lossy(name)
        );
    }
    Ok(())
}

/// Start with an empty reflog. The expiring bundle isn't an upstream to
/// fetch from or mirror to.
pub(crate) fn clone_bundle(bundle: &Path, restored: &Path) -> Result<()> {
    util::command_output(
        unbound_git()
            .args([
                "clone",
                "--mirror",
                "--template=",
                "-c",
                "core.logAllRefUpdates=false",
                "--",
            ])
            .arg(bundle)
            .arg(restored),
    )?;
    git(restored, &["config", "--remove-section", "remote.origin"])?;
    Ok(())
}

pub(crate) fn common_dir(checkout: &Path) -> Result<PathBuf> {
    let common = PathBuf::from(git(
        checkout,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?);
    Ok(common.canonicalize().unwrap_or(common))
}

/// The latest default-branch commit that `repo` and a primary checkout share.
/// The checkout must hold all its history and keep the commit on its own
/// remote default branch, so nothing there prunes it while the save lasts.
fn shared_base(repo: &Path, refs: &Refs, checkouts: &[PathBuf]) -> Result<Option<Base>> {
    let tip = |repo: &Path| {
        let name = default_ref(repo)?;
        let commit = format!("{name}^{{commit}}");
        git(repo, &["rev-parse", "--verify", "--quiet", &commit]).ok()
    };
    let own = tip(repo);
    let shared = checkouts.iter().find_map(|checkout| {
        let theirs = tip(checkout)?;
        let commit = match &own {
            Some(own) if succeeds(checkout, &["merge-base", "--is-ancestor", own, &theirs]) => {
                own.clone()
            }
            _ if succeeds(repo, &["cat-file", "-e", &format!("{theirs}^{{commit}}")]) => theirs,
            _ => return None,
        };
        let admin = common_dir(checkout).ok()?;
        let complete = !admin.join("shallow").exists()
            && missing_blobs(&admin).is_ok_and(|missing| missing.is_empty());
        complete.then(|| (checkout.clone(), commit))
    });
    let Some((checkout, commit)) = shared else {
        return Ok(None);
    };
    // Git refuses a bundle in which every ref is left out.
    let exclude = format!("^{commit}");
    let own_commits =
        run(repository_command(repo).args(["rev-list", "--count", "--all", &exclude]))?;
    if own_commits == "0" {
        return Ok(None);
    }
    // The index is JSON; a repository with other ref names is saved whole.
    let tips: Option<BTreeMap<_, _>> = refs
        .tips
        .iter()
        .map(|(name, oid)| Some((String::from_utf8(name.clone()).ok()?, oid.clone())))
        .collect();
    Ok(tips.map(|tips| Base {
        checkout,
        commit,
        tips,
    }))
}

/// Rebuild a repository from the history its checkout shares and the rest in
/// the bundle. The result depends on neither afterwards.
pub(crate) fn restore_based(
    bundle: &Path,
    base: &Base,
    links: &RefLinks,
    restored: &Path,
) -> Result<()> {
    const SHARED: &str = "refs/sweep-restore/base";
    let Base {
        checkout, commit, ..
    } = base;
    ensure!(
        succeeds(
            checkout,
            &["cat-file", "-e", &format!("{commit}^{{commit}}")]
        ),
        "the save leaves out history up to {commit}, which {} no longer has; fetch or clone \
         that repository there again, then restore with a new --into",
        checkout.display()
    );
    init_archive(&common_dir(checkout)?, restored, None)?;
    util::command_output(
        repository_command(restored)
            .args([
                "fetch",
                "--no-tags",
                "--no-write-fetch-head",
                "--no-auto-maintenance",
                "--",
            ])
            .arg(checkout)
            .arg(format!("{commit}:{SHARED}")),
    )?;
    util::command_output(
        repository_command(restored)
            .args(["bundle", "unbundle"])
            .arg(bundle),
    )?;
    let tips = base
        .tips
        .iter()
        .map(|(name, oid)| (name.as_bytes(), oid.as_str()));
    create_refs(restored, tips, links)?;
    git(restored, &["update-ref", "-d", SHARED])?;
    Ok(())
}

/// Create every ref except `HEAD` and symbolic ones, which
/// `RefLinks::restore` adds.
fn create_refs<'a>(
    restored: &Path,
    tips: impl Iterator<Item = (&'a [u8], &'a str)>,
    links: &RefLinks,
) -> Result<()> {
    use std::io::Seek;
    let mut updates = tempfile::tempfile_in(restored)?;
    for (name, oid) in tips {
        if name != b"HEAD"
            && !links
                .symbolic
                .iter()
                .any(|(link, _)| link.as_bytes() == name)
        {
            updates.write_all(b"create ")?;
            updates.write_all(name)?;
            writeln!(updates, " {oid}")?;
        }
    }
    updates.rewind()?;
    util::command_output(
        command(restored)
            .args(["update-ref", "--stdin"])
            .stdin(updates),
    )?;
    Ok(())
}

pub(crate) fn tree_available(repo: &Path, revision: &str) -> Result<bool> {
    // Walk only the requested snapshot, not its potentially partial history.
    Ok(git(
        repo,
        &[
            "rev-list",
            "--objects",
            "--quiet",
            "--missing=print",
            &format!("{revision}^{{tree}}"),
        ],
    )?
    .is_empty())
}

fn init_archive(repo: &Path, restored: &Path, shallow: Option<&[u8]>) -> Result<()> {
    let object_format = run(repository_command(repo).args(["rev-parse", "--show-object-format"]))?;
    util::command_output(
        unbound_git()
            .args(["init", "--bare", "--template=", "--ref-format=files"])
            .arg(format!("--object-format={object_format}"))
            .arg(restored),
    )?;
    git(restored, &["config", "core.logAllRefUpdates", "false"])?;
    // Bundles do not carry shallow boundaries. Install them before Git
    // checks the imported pack's connectivity, using only the source's cuts.
    if let Some(shallow) = shallow {
        fs::write(restored.join("shallow"), shallow)?;
    }
    Ok(())
}

fn restore_shallow(bundle: &Path, restored: &Path, has_head: bool) -> Result<()> {
    let mut fetch = repository_command(restored);
    fetch
        .args([
            "fetch",
            "--no-tags",
            "--no-write-fetch-head",
            "--no-auto-maintenance",
            "--",
        ])
        .arg(bundle)
        .arg("+refs/*:refs/*");
    if has_head {
        // A detached checkout can advertise HEAD as its only bundle ref.
        fetch.arg("HEAD");
    }
    util::command_output(&mut fetch)?;
    Ok(())
}

/// Pack only reachable data. Never copy a clone's config, credentials,
/// alternates, hooks or linked-worktree registrations into the archive.
fn restore_partial(repo: &Path, restored: &Path, expected: &Refs) -> Result<()> {
    let mut revisions = tempfile::tempfile_in(restored)?;
    for oid in expected.tips.values() {
        writeln!(revisions, "{oid}")?;
    }
    for entry in &expected.stash {
        writeln!(revisions, "{}", entry.commit)?;
    }
    use std::io::Seek;
    revisions.rewind()?;
    let pack = restored.join("objects/pack/pack");
    let hash = run(repository_command(repo)
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .args([
            "pack-objects",
            "--revs",
            "--missing=allow-promisor",
            "--max-pack-size=0",
        ])
        .arg(&pack)
        .stdin(revisions))?;
    ensure!(
        !hash.is_empty() && hash.bytes().all(|b| b.is_ascii_hexdigit()),
        "expected one recovery pack"
    );
    fs::write(pack.with_file_name(format!("pack-{hash}.promisor")), [])?;
    git(restored, &["config", "remote.origin.promisor", "true"])?;
    let tips = expected
        .tips
        .iter()
        .map(|(name, oid)| (name.as_slice(), oid.as_str()));
    create_refs(restored, tips, &expected.links)
}

struct PendingRepository {
    directory: tempfile::TempDir,
    artifact: PathBuf,
    refs: Refs,
    partial: bool,
    base: Option<Base>,
}

/// Prepare recoveries in private directories so verification can run in parallel.
fn prepare_repository(
    repo: &Path,
    directory: &Path,
    checkouts: &[PathBuf],
) -> Result<PendingRepository> {
    check_lfs_store(repo)?;
    let expected = verified_refs(repo)?;
    let pending = tempfile::tempdir_in(directory)?;
    let bundle = pending.path().join("saved.bundle");
    let restored = pending.path().join("restored.git");
    let missing = missing_blobs(repo)?;
    let partial = !missing.is_empty();
    let base = if partial || expected.shallow.is_some() {
        None
    } else {
        shared_base(repo, &expected, checkouts)?
    };
    if partial || expected.shallow.is_some() {
        init_archive(repo, &restored, expected.shallow.as_deref())?;
    }
    if partial {
        restore_partial(repo, &restored, &expected)?;
    } else {
        let mut pack = repository_command(repo);
        pack.args(["bundle", "create"])
            .arg(&bundle)
            .arg("--all")
            // Explicit commits add older stash objects without creating bundle refs.
            .args(expected.stash.iter().map(|entry| &entry.commit))
            .args(base.iter().map(|base| format!("^{}", base.commit)));
        util::command_output(&mut pack)?;
        if expected.shallow.is_some() {
            restore_shallow(&bundle, &restored, expected.has_head())?;
        } else if let Some(base) = &base {
            restore_based(&bundle, base, &expected.links, &restored)?;
        } else {
            clone_bundle(&bundle, &restored)?;
        }
    }
    expected.links.restore(&restored, &expected.stash)?;
    ensure!(
        verified_refs(&restored)? == expected,
        "restored repository has different refs, stash history, or shallow boundaries"
    );
    if partial {
        git(&restored, &["fsck", "--full", "--no-dangling"])?;
        ensure!(
            missing_blobs(&restored)? == missing && missing_blobs(repo)? == missing,
            "partial recovery has a different set of missing blobs"
        );
        check_wip_trees(&restored, &expected)?;
    }
    let artifact = if partial || expected.shallow.is_some() {
        let archive = pending.path().join("saved.tar");
        let mut tar = tar::Builder::new(fs::File::create(&archive)?);
        tar.follow_symlinks(false);
        tar.append_dir_all("restored.git", &restored)?;
        tar.finish()?;
        archive
    } else {
        bundle
    };
    ensure!(refs(repo)? == expected, "repository changed while saving");
    fs::File::open(&artifact)?.sync_all()?;
    Ok(PendingRepository {
        directory: pending,
        artifact,
        refs: expected,
        partial,
        base,
    })
}

fn publish_file(artifact: &Path, directory: &Path, stem: &str, extension: &str) -> Result<PathBuf> {
    let mut file = directory.join(format!("{stem}.{extension}"));
    let mut number = 2;
    while file.exists() {
        file = directory.join(format!("{stem}-{number}.{extension}"));
        number += 1;
    }
    fs::hard_link(artifact, &file)?;
    fs::File::open(directory)?.sync_all()?;
    Ok(file)
}

impl PendingRepository {
    /// Only the cleanup thread assigns names and publishes artifacts.
    fn publish(self, stem: &str) -> Result<(Refs, Place)> {
        let directory = self
            .directory
            .path()
            .parent()
            .context("recovery staging directory has no parent")?;
        let shallow = self.refs.shallow.is_some();
        let extension = if shallow || self.partial {
            "tar"
        } else {
            "bundle"
        };
        let file = publish_file(&self.artifact, directory, stem, extension)?;
        let place = if self.partial {
            Place::PartialArchive { file }
        } else if shallow {
            Place::ShallowArchive { file }
        } else {
            Place::Bundle {
                file,
                links: self.refs.links.clone(),
                stash: self.refs.stash.clone(),
                base: self.base,
            }
        };
        Ok((self.refs, place))
    }
}

/// Record each recovery before the workspace can be removed, and return the
/// saved refs so the remover can detect changes after a long save.
pub(crate) fn apply(
    workspace: &Path,
    saves: &[Save],
    store: &Store<'_>,
    discard_scratch: bool,
) -> Result<BTreeMap<PathBuf, Refs>> {
    let timestamp = SystemTime::now().duration_since(UNIX_EPOCH)?;
    let record = |place| {
        store.record(Saved {
            at: timestamp.as_secs(),
            nanos: timestamp.subsec_nanos(),
            workspace: workspace.to_owned(),
            place,
        })
    };
    let mut saves = saves.to_vec();
    saves.sort();
    saves.dedup();
    let repositories: Vec<_> = saves
        .iter()
        .filter_map(|save| match save {
            Save::Repository { repo } => Some(repo.as_path()),
            _ => None,
        })
        .collect();
    for save in &saves {
        if let Save::Scratch(files) = save
            && !files.is_empty()
        {
            let file = scratch::save(workspace, files, store.bundles)?;
            println!("Saved {} scratch files in {}", files.len(), file.display());
            record(Place::Scratch {
                file,
                count: files.len(),
            })?;
        }
        let Save::Wip {
            checkout,
            repo,
            dirty,
        } = save
        else {
            continue;
        };
        println!("Saving WIP from {}", checkout.display());
        let (branch, commit) = save_wip(
            workspace,
            checkout,
            *dirty,
            &store.note,
            discard_scratch && checkout == workspace,
        )
        .with_context(|| format!("save {}", checkout.display()))?;
        println!("Saved {} as branch {branch}", checkout.display());
        // A branch in a repository that goes too travels with it.
        if repositories.binary_search(&repo.as_path()).is_err() {
            record(Place::Branch {
                repo: repo.clone(),
                branch,
                commit,
            })?;
        }
    }
    let mut saved_refs = BTreeMap::new();
    if !repositories.is_empty() {
        fs::create_dir_all(store.bundles)?;
    }
    // Bound the temporary disk usage and number of concurrent Git processes.
    let jobs = std::thread::available_parallelism().map_or(1, |cpus| cpus.get().min(3));
    for (batch, repos) in repositories.chunks(jobs).enumerate() {
        let first = batch * jobs + 1;
        println!(
            "Saving Git repositories {first}–{} of {} in {}",
            first + repos.len() - 1,
            repositories.len(),
            workspace.display()
        );
        let pending = crate::tree_scan::parallel(repos, |repo| {
            prepare_repository(repo, store.bundles, store.checkouts)
                .with_context(|| format!("save Git repository {}", repo.display()))
        });
        for (&repo, recovery) in repos.iter().zip(pending) {
            let checkout = if repo.file_name() == Some(OsStr::new(".git")) {
                repo.parent().context("Git directory has no checkout")?
            } else {
                repo
            };
            let (refs, place) = recovery?
                .publish(&label(workspace, checkout))
                .with_context(|| format!("publish Git recovery for {}", checkout.display()))?;
            let (format, file) = match &place {
                Place::Bundle { file, .. } => ("bundle", file),
                Place::ShallowArchive { file } => ("shallow recovery archive", file),
                Place::PartialArchive { file } => ("partial recovery archive", file),
                Place::Branch { .. } | Place::Scratch { .. } | Place::Orphan { .. } => {
                    unreachable!()
                }
            };
            println!(
                "Saved {} as {format} {}",
                checkout.display(),
                file.display()
            );
            if let Place::Bundle {
                base: Some(base), ..
            } = &place
            {
                println!(
                    "It leaves out the history up to {} that {} has",
                    base.commit,
                    base.checkout.display()
                );
            }
            record(place)?;
            saved_refs.insert(repo.to_owned(), refs);
        }
    }
    // Last, so a repository that can't be saved doesn't add an archive every run.
    for save in &saves {
        if let Save::Orphan { checkout, files } = save {
            for path in files.skipped() {
                println!(
                    "Not archiving {}: a package cache, disposable scratch or a repository checked separately",
                    checkout.join(path).display()
                );
            }
            if !files.is_empty() {
                let (file, sha256) = orphan::save(workspace, checkout, files, store.bundles)
                    .with_context(|| format!("save the files of {}", checkout.display()))?;
                println!(
                    "Saved the files of {} in {}. Its Git registration was already gone, so sweep could not check its history",
                    checkout.display(),
                    file.display()
                );
                record(Place::Orphan {
                    file,
                    checkout: checkout.clone(),
                    sha256,
                })?;
            }
        }
    }
    Ok(saved_refs)
}

/// sudo without a password, when this account has it.
fn sudo() -> Option<&'static Path> {
    static SUDO: OnceLock<Option<PathBuf>> = OnceLock::new();
    SUDO.get_or_init(|| {
        ["/run/wrappers/bin/sudo", "/usr/bin/sudo"]
            .into_iter()
            .map(PathBuf::from)
            .find(|sudo| {
                sudo.exists()
                    && Command::new(sudo)
                        .args(["-n", "true"])
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status()
                        .is_ok_and(|status| status.success())
            })
    })
    .as_deref()
}

/// `fs::remove_dir_all` over subtrees in parallel. Unlinking dominates on
/// btrfs, and threads overlap it: about 1.6 times faster on 200k files.
/// The top levels are split until there are enough subtrees to share; their
/// directories go last, deepest first. Each split directory is opened without
/// following symlinks and then named through its descriptor, so swapping it
/// for a symlink mid-walk cannot redirect the removal outside `root`.
pub(crate) fn remove_dir_all_parallel(root: &Path) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;
    const SUBTREES: usize = 64;
    const SPLIT_DEPTH: usize = 4;
    if !root.symlink_metadata()?.is_dir() {
        return fs::remove_file(root);
    }
    let open = |path: &Path| {
        fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(path)
    };
    let held =
        |directory: &fs::File| PathBuf::from(format!("/proc/self/fd/{}", directory.as_raw_fd()));
    let mut opened = vec![open(root)?];
    // Split directories, as (parent in `opened`, name), in walk order.
    let mut split = Vec::new();
    let mut listing = vec![0];
    let mut level = Vec::new();
    for depth in 0.. {
        for parent in listing.drain(..) {
            for entry in fs::read_dir(held(&opened[parent]))? {
                let entry = entry?;
                if entry.file_type()?.is_dir() {
                    level.push((parent, entry.file_name()));
                } else {
                    fs::remove_file(held(&opened[parent]).join(entry.file_name()))?;
                }
            }
        }
        if level.is_empty() || level.len() >= SUBTREES || depth == SPLIT_DEPTH {
            break;
        }
        for (parent, name) in level.drain(..) {
            listing.push(opened.len());
            opened.push(open(&held(&opened[parent]).join(&name))?);
            split.push((parent, name));
        }
    }
    let subtree = |(parent, name): &(usize, std::ffi::OsString)| held(&opened[*parent]).join(name);
    for result in crate::tree_scan::parallel(&level, |entry| fs::remove_dir_all(subtree(entry))) {
        result?;
    }
    for entry in split.iter().rev() {
        fs::remove_dir(subtree(entry))?;
    }
    fs::remove_dir(root)
}

/// Remove a workspace folder; files another user owns go through sudo.
pub(crate) fn remove_tree(path: &Path) -> Result<()> {
    match remove_dir_all_parallel(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            let sudo = sudo().with_context(|| format!("remove {}: {error}", path.display()))?;
            let home = PathBuf::from(std::env::var_os("HOME").context("HOME is unset")?);
            ensure!(
                path.is_absolute()
                    && path.starts_with(&home)
                    && path.components().count() >= home.components().count() + 2
                    && path.canonicalize()? == path,
                "refusing to remove {} as root",
                path.display()
            );
            util::command_output(
                Command::new(sudo)
                    .args(["-n", "rm", "-rf", "--one-file-system", "--"])
                    .arg(path),
            )?;
            ensure!(!path.exists(), "{} survived sudo rm", path.display());
            Ok(())
        }
        Err(error) => Err(error).with_context(|| format!("remove {}", path.display())),
    }
}

/// The branch a linked worktree has checked out, to delete once merged.
pub(crate) fn watch(worktree: &Path, repo: &Path) -> Option<Watched> {
    let head = git(worktree, &["rev-parse", "--symbolic-full-name", "HEAD"]).ok()?;
    let branch = head.strip_prefix("refs/heads/")?;
    if branch.starts_with("sweep/wip/") || matches!(branch, "main" | "master") {
        return None;
    }
    Some(Watched {
        at: now(),
        repo: repo.to_owned(),
        branch: branch.to_owned(),
        tip: git(worktree, &["rev-parse", "HEAD"]).ok()?,
    })
}

/// Delete watched branches the default branch contains; keep watching the
/// rest a while. A branch someone moved or checked out is theirs again.
pub(crate) fn prune_branches(watched: Vec<Watched>, now: u64) -> Vec<Watched> {
    watched
        .into_iter()
        .filter(|entry| {
            if now.saturating_sub(entry.at) > WATCH_BRANCH_DAYS * DAY {
                return false;
            }
            let reference = format!("refs/heads/{}", entry.branch);
            match git(
                &entry.repo,
                &["rev-parse", "--verify", "--quiet", &reference],
            ) {
                Ok(tip) if tip == entry.tip => {}
                _ => return false,
            }
            let checked_out =
                git(&entry.repo, &["worktree", "list", "--porcelain"]).is_ok_and(|list| {
                    list.lines()
                        .any(|line| line == format!("branch {reference}"))
                });
            if checked_out {
                return false;
            }
            let Some(base) = default_ref(&entry.repo) else {
                return true;
            };
            if !succeeds(
                &entry.repo,
                &["merge-base", "--is-ancestor", &entry.tip, &base],
            ) {
                return true;
            }
            match git(&entry.repo, &["branch", "-D", &entry.branch]) {
                Ok(_) => println!(
                    "Deleted branch {} of {}: {base} contains it",
                    entry.branch,
                    entry.repo.display()
                ),
                Err(error) => eprintln!("delete branch {}: {error:#}", entry.branch),
            }
            false
        })
        .collect()
}

/// Drop saved work older than `KEEP_SAVED_DAYS`, and records of work gone.
pub(crate) fn expire(saved: Vec<Saved>, now: u64) -> Vec<Saved> {
    saved
        .into_iter()
        .filter(|entry| {
            let old = entry.expired(now);
            match &entry.place {
                Place::Branch {
                    repo,
                    branch,
                    commit,
                } => {
                    let reference = format!("refs/heads/{branch}");
                    let current = git(repo, &["rev-parse", "--verify", "--quiet", &reference]);
                    if current.as_ref().ok() != Some(commit) {
                        return false;
                    }
                    if old {
                        match git(repo, &["branch", "-D", branch]) {
                            Ok(_) => {
                                println!("Dropped saved branch {branch} of {}", repo.display())
                            }
                            Err(error) => eprintln!("drop {branch}: {error:#}"),
                        }
                    }
                    !old
                }
                Place::Bundle { file, .. }
                | Place::Scratch { file, .. }
                | Place::Orphan { file, .. }
                | Place::ShallowArchive { file }
                | Place::PartialArchive { file } => {
                    if !file.exists() {
                        return false;
                    }
                    if old {
                        match fs::remove_file(file) {
                            Ok(()) => println!("Dropped saved recovery file {}", file.display()),
                            Err(error) => eprintln!("drop {}: {error}", file.display()),
                        }
                    }
                    !old
                }
            }
        })
        .collect()
}

/// Where recovery files for removed repositories go.
pub(crate) fn bundles(home: &Path) -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local/share"))
        .join("sweep/bundles")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn save_repository(repo: &Path, directory: &Path, stem: &str) -> Result<(Refs, Place)> {
        prepare_repository(repo, directory, &[])?.publish(stem)
    }

    fn run_git(cwd: &Path, args: &[&str]) -> Result<String> {
        run(Command::new("git")
            .arg("-C")
            .arg(cwd)
            .args([
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@example.invalid",
            ])
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1"))
    }

    /// A clone of a repository with one commit on `main`, pushed.
    #[test]
    fn parallel_removal_empties_deep_and_wide_trees_without_following_symlinks() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let outside = temp.path().join("outside");
        fs::create_dir(&outside)?;
        fs::write(outside.join("keep"), "")?;
        let root = temp.path().join("root");
        let deep = root.join("a/b/c/d/e/f");
        fs::create_dir_all(&deep)?;
        fs::write(deep.join("file"), "")?;
        for wide in 0..100 {
            fs::create_dir_all(root.join(format!("wide/{wide}/inner")))?;
            fs::write(root.join(format!("wide/{wide}/file")), "")?;
        }
        std::os::unix::fs::symlink(&outside, root.join("a/b/link"))?;
        std::os::unix::fs::symlink(&outside, root.join("a/b/c/d/e/link"))?;
        fs::write(root.join("top"), "")?;
        remove_dir_all_parallel(&root)?;
        assert!(!root.exists());
        assert!(outside.join("keep").exists());
        // A symlink root is unlinked, not followed.
        std::os::unix::fs::symlink(&outside, &root)?;
        remove_dir_all_parallel(&root)?;
        assert!(root.symlink_metadata().is_err() && outside.join("keep").exists());
        Ok(())
    }

    fn clone() -> Result<(tempfile::TempDir, PathBuf)> {
        let temp = tempfile::tempdir()?;
        let base = temp.path().canonicalize()?;
        run_git(
            &base,
            &["init", "--quiet", "--bare", "-b", "main", "remote.git"],
        )?;
        let checkout = base.join("checkout");
        run_git(&base, &["clone", "--quiet", "remote.git", "checkout"])?;
        fs::write(checkout.join("file.txt"), "one\n")?;
        run_git(&checkout, &["add", "file.txt"])?;
        run_git(&checkout, &["commit", "--quiet", "-m", "init"])?;
        run_git(&checkout, &["push", "--quiet", "origin", "main"])?;
        Ok((temp, checkout))
    }

    #[test]
    fn refuses_to_bundle_refs_that_git_cannot_list() -> Result<()> {
        let (_temp, checkout) = clone()?;
        let repo = checkout.join(".git");
        let bundle = checkout.with_file_name("saved.bundle");
        run_git(
            &repo,
            &["symbolic-ref", "refs/keep/alias", "refs/heads/unborn"],
        )?;
        assert!(run_git(&repo, &["for-each-ref", "refs/keep"]).is_ok_and(|refs| refs.is_empty()));
        let error = save_repository(&repo, bundle.parent().unwrap(), "saved").unwrap_err();
        assert!(format!("{error:#}").contains("refs/keep/alias"));
        assert!(!bundle.exists());
        Ok(())
    }

    #[test]
    fn bundle_restores_older_stashes_in_order() -> Result<()> {
        for format in ["files", "reftable"] {
            let (_temp, checkout) = clone()?;
            if format == "reftable" {
                run_git(&checkout, &["refs", "migrate", "--ref-format=reftable"])?;
            }
            for (content, label) in [("first", "-keep this"), ("second", "keep that")] {
                fs::write(checkout.join("file.txt"), content)?;
                let oid = run_git(&checkout, &["stash", "create", "commit message"])?;
                run_git(&checkout, &["stash", "store", "-m", label, &oid])?;
            }
            let repo = checkout.join(".git");
            let expected = stash_history(&repo)?;
            let older = run_git(&repo, &["rev-parse", "stash@{1}"])?;
            assert_eq!(expected[0].message, "-keep this");
            let file = checkout.with_file_name("saved.bundle");
            let (refs, _) = save_repository(&repo, file.parent().unwrap(), "saved")?;
            assert_eq!(stash_history(&repo)?, expected);
            fs::remove_dir_all(&checkout)?;
            let base = file.parent().unwrap();
            let restored = base.join("restored.git");
            clone_bundle(&file, &restored)?;
            refs.links.restore(&restored, &refs.stash)?;
            assert_eq!(stash_history(&restored)?, expected);
            assert_eq!(run_git(&restored, &["rev-parse", "stash@{1}"])?, older);
            assert_eq!(
                run_git(&restored, &["show", "stash@{1}:file.txt"])?,
                "first"
            );
        }
        Ok(())
    }

    #[test]
    fn bundle_leaves_out_history_a_checkout_has() -> Result<()> {
        let (_temp, primary) = clone()?;
        let base = primary.parent().unwrap();
        run_git(base, &["clone", "--quiet", "remote.git", "copy"])?;
        let copy = base.join("copy");
        // The primary checkout moves on; only the shared part may be left out.
        fs::write(primary.join("file.txt"), "newer\n")?;
        run_git(&primary, &["commit", "--quiet", "-am", "newer"])?;
        run_git(&primary, &["push", "--quiet", "origin", "main"])?;
        run_git(&copy, &["switch", "--quiet", "-c", "work"])?;
        fs::write(copy.join("file.txt"), "two\n")?;
        run_git(&copy, &["commit", "--quiet", "-am", "local work"])?;
        for content in ["first", "second"] {
            fs::write(copy.join("file.txt"), content)?;
            run_git(&copy, &["stash", "push", "--quiet", "-m", content])?;
        }
        let repo = copy.join(".git");
        let expected = verified_refs(&repo)?;
        let shared = run_git(&repo, &["rev-parse", "origin/main"])?;
        let (_, place) =
            prepare_repository(&repo, base, std::slice::from_ref(&primary))?.publish("saved")?;
        // The index round-trips, and indexes from before bases still load.
        let place: Place = serde_json::from_value(serde_json::to_value(&place)?)?;
        let old = serde_json::json!({"kind": "bundle", "file": "/old.bundle"});
        assert!(matches!(
            serde_json::from_value(old)?,
            Place::Bundle { base: None, .. }
        ));
        let Place::Bundle {
            file,
            links,
            stash,
            base: Some(left_out),
        } = place
        else {
            panic!("expected a bundle with a base, got {place:?}");
        };
        assert_eq!((&left_out.checkout, &left_out.commit), (&primary, &shared));
        // On its own the bundle is incomplete: it needs the shared commit.
        assert!(clone_bundle(&file, &base.join("alone.git")).is_err());
        fs::remove_dir_all(&copy)?;
        let restored = base.join("restored.git");
        restore_based(&file, &left_out, &links, &restored)?;
        links.restore(&restored, &stash)?;
        // The restored repository stands alone once the checkout is gone.
        fs::remove_dir_all(&primary)?;
        assert_eq!(verified_refs(&restored)?, expected);
        assert_eq!(
            run_git(&restored, &["show", "stash@{1}:file.txt"])?,
            "first"
        );
        let error = restore_based(&file, &left_out, &links, &base.join("late.git")).unwrap_err();
        assert!(format!("{error:#}").contains("no longer has"), "{error:#}");
        Ok(())
    }

    #[test]
    fn shallow_archive_restores_detached_head_and_stash_without_the_source() -> Result<()> {
        let (_temp, upstream) = clone()?;
        fs::write(upstream.join("file.txt"), "shallow root")?;
        run_git(&upstream, &["commit", "--quiet", "-am", "second commit"])?;
        let base = upstream.parent().unwrap();
        let source = base.join("shallow");
        let url = format!("file://{}", upstream.display());
        run_git(
            base,
            &[
                "clone",
                "--depth=1",
                "--revision=refs/heads/main",
                &url,
                "shallow",
            ],
        )?;
        let boundary = run_git(&source, &["rev-parse", "HEAD"])?;
        let missing_parent = run_git(&upstream, &["rev-parse", "HEAD^"])?;
        assert!(run_git(&source, &["cat-file", "-e", &missing_parent]).is_err());
        run_git(
            &source,
            &["commit", "--quiet", "--allow-empty", "-m", "local work"],
        )?;
        for content in ["first stash", "second stash"] {
            fs::write(source.join("file.txt"), content)?;
            run_git(&source, &["stash", "push", "-m", content])?;
        }
        let repo = source.join(".git");
        let expected = verified_refs(&repo)?;
        let (_, place) = save_repository(&repo, base, "saved")?;
        let Place::ShallowArchive { file } = place else {
            panic!("expected a shallow recovery archive");
        };
        fs::remove_dir_all(&source)?;
        fs::remove_dir_all(&upstream)?;
        util::command_output(
            Command::new("tar")
                .current_dir(base)
                .args(["--extract", "--keep-old-files", "--file"])
                .arg(file),
        )?;
        let restored = base.join("restored.git");
        assert_eq!(verified_refs(&restored)?, expected);
        assert_eq!(run_git(&restored, &["rev-parse", "HEAD^"])?, boundary);
        assert_eq!(
            run_git(&restored, &["show", "stash@{1}:file.txt"])?,
            "first stash"
        );
        Ok(())
    }

    #[test]
    fn refuses_to_bundle_an_incomplete_stash_log() -> Result<()> {
        let (_temp, checkout) = clone()?;
        fs::write(checkout.join("file.txt"), "stash me")?;
        run_git(&checkout, &["stash", "push"])?;
        let repo = checkout.join(".git");
        let log = repo.join("logs/refs/stash");
        fs::rename(&log, log.with_file_name("original"))?;
        std::os::unix::fs::symlink("missing", &log)?;
        let file = checkout.with_file_name("saved.bundle");
        let error = save_repository(&repo, file.parent().unwrap(), "saved").unwrap_err();
        assert!(format!("{error:#}").contains("stash reflog path"));
        assert!(!file.exists());
        Ok(())
    }

    #[test]
    fn refuses_to_bundle_a_reftable_stash_with_a_missing_commit() -> Result<()> {
        let (_temp, checkout) = clone()?;
        run_git(&checkout, &["refs", "migrate", "--ref-format=reftable"])?;
        for content in ["first", "second"] {
            fs::write(checkout.join("file.txt"), content)?;
            run_git(&checkout, &["stash", "push"])?;
        }
        let repo = checkout.join(".git");
        let older = run_git(&repo, &["rev-parse", "stash@{1}"])?;
        assert_eq!(stash_history(&repo)?.len(), 2);
        let (prefix, suffix) = older.split_at(2);
        fs::remove_file(repo.join("objects").join(prefix).join(suffix))?;
        let file = checkout.with_file_name("saved.bundle");
        let error = save_repository(&repo, file.parent().unwrap(), "saved").unwrap_err();
        assert!(format!("{error:#}").contains(&older));
        assert!(!file.exists());
        Ok(())
    }

    #[test]
    fn refuses_to_bundle_a_corrupt_reftable_log() -> Result<()> {
        let (_temp, checkout) = clone()?;
        run_git(&checkout, &["refs", "migrate", "--ref-format=reftable"])?;
        for content in ["first", "second"] {
            fs::write(checkout.join("file.txt"), content)?;
            run_git(&checkout, &["stash", "push"])?;
        }
        let repo = checkout.join(".git");
        let tables = repo.join("reftable");
        let list = fs::read_to_string(tables.join("tables.list"))?;
        let newest = tables.join(list.lines().last().context("missing ref table")?);
        let mut table = fs::read(&newest)?;
        // The footer stores the log offset before the log index offset and CRC.
        let footer_field = table.len() - 20;
        let offset = u64::from_be_bytes(table[footer_field..footer_field + 8].try_into()?) as usize;
        // In a log-only table the log block starts immediately after the header.
        let offset = if offset == 0 {
            match table[4] {
                1 => 24,
                2 => 28,
                version => anyhow::bail!("unexpected reftable format {version}"),
            }
        } else {
            offset
        };
        assert_eq!(table[offset], b'g');
        table[offset + 4] = 0; // Break zlib without touching refs or the footer.
        fs::write(&newest, table)?;
        run_git(&repo, &["refs", "verify", "--strict"])?;
        let file = checkout.with_file_name("saved.bundle");
        let error = save_repository(&repo, file.parent().unwrap(), "saved").unwrap_err();
        assert!(format!("{error:#}").contains("list reflogs"));
        assert!(!file.exists());
        Ok(())
    }

    #[test]
    fn edits_already_on_the_default_branch_need_no_saving() -> Result<()> {
        let (_temp, checkout) = clone()?;
        // The same edit landed upstream some other way, such as a squash.
        let other = checkout.with_file_name("other");
        run_git(
            checkout.parent().unwrap(),
            &["clone", "--quiet", "remote.git", "other"],
        )?;
        fs::write(other.join("file.txt"), "two\n")?;
        run_git(&other, &["commit", "--quiet", "-am", "landed"])?;
        run_git(&other, &["push", "--quiet", "origin", "main"])?;
        run_git(&checkout, &["fetch", "--quiet"])?;
        fs::write(checkout.join("file.txt"), "two\n")?;
        let repo = checkout.join(".git");
        let paths = [PathBuf::from("file.txt")];
        assert_eq!(plan_dirty(&checkout, &paths, &repo)?, None);
        fs::write(checkout.join("file.txt"), "three\n")?;
        assert!(matches!(
            plan_dirty(&checkout, &paths, &repo)?,
            Some(Save::Wip { dirty: true, .. })
        ));
        // A new file the default branch lacks is work.
        fs::write(checkout.join("file.txt"), "two\n")?;
        fs::write(checkout.join("new.txt"), "new\n")?;
        let paths = [PathBuf::from("file.txt"), PathBuf::from("new.txt")];
        assert!(plan_dirty(&checkout, &paths, &repo)?.is_some());
        Ok(())
    }

    #[test]
    fn wip_commits_leave_the_checkout_alone() -> Result<()> {
        let (_temp, checkout) = clone()?;
        fs::write(checkout.join("file.txt"), "edited\n")?;
        fs::write(checkout.join("untracked.txt"), "new\n")?;
        let saves = [Save::Wip {
            checkout: checkout.clone(),
            repo: checkout.join(".git"),
            dirty: true,
        }];
        let store = Store {
            bundles: &checkout.with_file_name("bundles"),
            note: "T3 threads: none".into(),
            index: &checkout.with_file_name("saved.json"),
            checkouts: &[],
        };
        apply(&checkout.with_file_name("workspace"), &saves, &store, false)?;
        let saved: Vec<Saved> = util::load_json(store.index)?;
        let Place::Branch { branch, .. } = &saved[0].place else {
            panic!("expected a branch");
        };
        assert!(branch.starts_with("sweep/wip/"), "{branch}");
        assert_eq!(
            run_git(&checkout, &["show", &format!("{branch}:file.txt")])?,
            "edited"
        );
        assert_eq!(
            run_git(&checkout, &["show", &format!("{branch}:untracked.txt")])?,
            "new"
        );
        // The checkout's branch and index are untouched.
        assert_eq!(run_git(&checkout, &["branch", "--show-current"])?, "main");
        assert_eq!(
            run_git(&checkout, &["status", "--porcelain"])?,
            " M file.txt\n?? untracked.txt"
        );
        Ok(())
    }

    #[test]
    fn merged_watched_branches_go_and_saved_work_expires() -> Result<()> {
        let (_temp, checkout) = clone()?;
        let tip = run_git(&checkout, &["rev-parse", "HEAD"])?;
        run_git(&checkout, &["branch", "merged"])?;
        run_git(&checkout, &["switch", "--quiet", "-c", "open"])?;
        run_git(
            &checkout,
            &["commit", "--quiet", "--allow-empty", "-m", "open"],
        )?;
        let open_tip = run_git(&checkout, &["rev-parse", "HEAD"])?;
        run_git(&checkout, &["switch", "--quiet", "main"])?;
        let watched = |branch: &str, tip: &str| Watched {
            at: now(),
            repo: checkout.clone(),
            branch: branch.into(),
            tip: tip.into(),
        };
        let left = prune_branches(
            vec![watched("merged", &tip), watched("open", &open_tip)],
            now(),
        );
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].branch, "open");
        assert!(run_git(&checkout, &["rev-parse", "--verify", "--quiet", "merged"]).is_err());
        // Saved work goes after its retention; a branch moved since is the user's.
        run_git(&checkout, &["branch", "sweep/wip/old", &open_tip])?;
        let saved = |branch: &str, commit: &str, at| Saved {
            at,
            nanos: 0,
            workspace: checkout.clone(),
            place: Place::Branch {
                repo: checkout.join(".git"),
                branch: branch.into(),
                commit: commit.into(),
            },
        };
        let later = now() + (KEEP_SAVED_DAYS + 1) * DAY;
        let kept = expire(vec![saved("sweep/wip/old", &open_tip, now())], now());
        assert_eq!(kept.len(), 1);
        assert!(expire(vec![saved("sweep/wip/old", &tip, now())], now()).is_empty());
        assert!(expire(kept, later).is_empty());
        assert!(
            run_git(
                &checkout,
                &["rev-parse", "--verify", "--quiet", "sweep/wip/old"]
            )
            .is_err()
        );
        Ok(())
    }
}
