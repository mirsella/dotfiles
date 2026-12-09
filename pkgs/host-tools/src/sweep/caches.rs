//! Package manager caches that grow without bound and that sweep can clear
//! without losing anything a later install cannot fetch again:
//!
//! - Bun's `@t@/*.pile` install staging files, which a crashed or cancelled
//!   `bun install` leaves behind, seven days after their last change.
//! - Paru package archives a newer build superseded, seven days old, while
//!   no package build runs.
//! - pnpm stores for store versions the installed pnpm no longer uses, 30
//!   days after anything last changed in them.
//! - npm's download cache, 30 days after npm last added to it.
//!
//! Every file or folder must belong to this user on a local writable mount,
//! and none may be open in or the working folder of a process.

use super::{
    Item, What,
    desktop::{
        CacheFile, Mount, directory, has_mount, mounts, on_writable_local_mount, open_cache_files,
        owned_dir, uid, xdg_home,
    },
};
use crate::{salvage, tree_scan, worktree_prune::process_paths};
use anyhow::{Context, Result, ensure};
use std::{
    collections::{BTreeMap, BTreeSet, btree_map::Entry},
    ffi::OsString,
    fs,
    io::{BufWriter, ErrorKind, Seek, Write},
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::MetadataExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, SystemTime},
};

/// Days before Bun staging files and superseded Paru archives go.
pub(super) const DAYS: u64 = 7;
/// Days a whole store or download cache sits unused before it goes.
pub(super) const UNUSED_DAYS: u64 = 30;

/// How long each cache keeps what it holds; `--older-than` sets one for all.
#[derive(Clone, Copy)]
pub(super) struct Keep(pub(super) Option<Duration>);

impl Keep {
    fn files(self) -> Duration {
        self.0.unwrap_or(Duration::from_secs(DAYS * 86_400))
    }

    fn stores(self) -> Duration {
        self.0.unwrap_or(Duration::from_secs(UNUSED_DAYS * 86_400))
    }
}

struct Superseded {
    archive: CacheFile,
    signature: Option<CacheFile>,
    newest: PathBuf,
}

/// Something a cache cleanup removes.
enum Found {
    /// A Bun staging file.
    Pile(CacheFile),
    Archive(Box<Superseded>),
    /// A whole pnpm store or npm cache.
    Folder {
        path: PathBuf,
        device: u64,
    },
}

struct Candidate {
    what: What,
    group: PathBuf,
    eligible_at: SystemTime,
    size: u64,
    found: Found,
}

/// The cache items, and a line per cache that could not be read.
pub(super) fn items(home: &Path, keep: Keep) -> Result<(Vec<Item>, Vec<String>)> {
    let (found, failures) = find(home, keep)?;
    let items = found
        .into_iter()
        .map(|candidate| Item {
            what: candidate.what,
            group: candidate.group,
            eligible_at: candidate.eligible_at,
            size: candidate.size,
        })
        .collect();
    Ok((items, failures))
}

/// Remove what is due by its group's limit. Returns a line per cache.
pub(super) fn remove(
    home: &Path,
    keep: Keep,
    limit: impl Fn(What, &Path) -> Option<SystemTime>,
) -> Result<Vec<String>> {
    let (found, mut failures) = find(home, keep)?;
    let due: Vec<_> = found
        .into_iter()
        .filter(|candidate| {
            limit(candidate.what, &candidate.group)
                .is_some_and(|limit| candidate.eligible_at <= limit)
        })
        .collect();
    ensure!(
        !due.is_empty() || failures.is_empty(),
        "{}",
        failures.join("\n")
    );
    if due.is_empty() {
        return Ok(Vec::new());
    }
    let open = open_cache_files()?;
    let processes = process_paths()?;
    let building = package_build()?;
    let mut counts: BTreeMap<What, (usize, u64)> = BTreeMap::new();
    let mut notes = Vec::new();
    for candidate in due {
        let removed = match &candidate.found {
            Found::Pile(file) => file.remove_if_unchanged(&open),
            Found::Archive(_) if building.is_some() => Ok(false),
            Found::Archive(package) => remove_archive(package, &open),
            Found::Folder { path, device } => {
                if let Some(process) = processes
                    .iter()
                    .find(|process| process.path.starts_with(path))
                {
                    notes.push(format!(
                        "Kept {}: {} ({}) uses it.",
                        path.display(),
                        process.name,
                        process.pid
                    ));
                    Ok(false)
                } else {
                    remove_folder(path, *device)
                }
            }
        };
        match removed {
            Ok(true) => {
                let count = counts.entry(candidate.what).or_default();
                count.0 += 1;
                count.1 = count.1.saturating_add(candidate.size);
            }
            Ok(false) => {}
            Err(error) => failures.push(format!("{}: {error:#}", candidate.group.display())),
        }
    }
    if let Some(process) = building {
        notes.push(format!("Kept Paru archives while {process} runs."));
    }
    ensure!(failures.is_empty(), "{}", failures.join("\n"));
    notes.extend(counts.into_iter().map(|(what, (count, size))| {
        format!(
            "Removed {count} {} ({}).",
            what.label(),
            super::human_size(size)
        )
    }));
    Ok(notes)
}

fn remove_archive(package: &Superseded, open: &BTreeSet<PathBuf>) -> Result<bool> {
    // Only while the archive that supersedes it is still there.
    if CacheFile::read(package.newest.clone())?.is_none()
        || !package.archive.remove_if_unchanged(open)?
    {
        return Ok(false);
    }
    if let Some(signature) = &package.signature {
        signature.remove_if_unchanged(open)?;
    }
    Ok(true)
}

fn remove_folder(path: &Path, device: u64) -> Result<bool> {
    match directory(path)? {
        Some(info) if info.dev() == device => {
            salvage::remove_dir_all_parallel(path)
                .with_context(|| format!("delete {}", path.display()))?;
            Ok(true)
        }
        _ => Ok(false),
    }
}

/// Every cache candidate, with a line per cache that could not be read: one
/// broken cache does not hide the others.
fn find(home: &Path, keep: Keep) -> Result<(Vec<Candidate>, Vec<String>)> {
    let mounted = mounts()?;
    let uid = uid();
    let open = open_cache_files()?;
    let mut found = Vec::new();
    let mut failures = Vec::new();
    let cache = xdg_home("XDG_CACHE_HOME", home, ".cache");
    let cache = match cache.canonicalize() {
        Ok(cache) => Some(cache).filter(|cache| on_writable_local_mount(cache, &mounted)),
        Err(error) if error.kind() == ErrorKind::NotFound => None,
        Err(error) => return Err(error).with_context(|| format!("resolve {}", cache.display())),
    };
    if let Some(cache) = &cache {
        if let Err(error) = bun_piles(cache, &mounted, uid, &open, keep, &mut found) {
            failures.push(format!("Bun: {error:#}"));
        }
        if let Err(error) = superseded_archives(cache, &mounted, uid, &open, keep, &mut found) {
            failures.push(format!("Paru: {error:#}"));
        }
    }
    let mut stores = unused_pnpm_stores(home, cache.as_deref());
    stores.push((What::Npm, npm_cache(home).join("_cacache")));
    for (what, path) in stores {
        if let Err(error) = unused_folder(what, &path, &mounted, uid, keep, &mut found) {
            failures.push(format!("{}: {error:#}", path.display()));
        }
    }
    Ok((found, failures))
}

fn bun_piles(
    cache: &Path,
    mounted: &[Mount],
    uid: u32,
    open: &BTreeSet<PathBuf>,
    keep: Keep,
    found: &mut Vec<Candidate>,
) -> Result<()> {
    let staging = cache.join("bun/@t@");
    if !on_writable_local_mount(&staging, mounted)
        || !owned_dir(&cache.join("bun"), uid)?
        || !owned_dir(&staging, uid)?
    {
        return Ok(());
    }
    for entry in fs::read_dir(&staging)? {
        let path = entry?.path();
        if path.extension().is_some_and(|ext| ext == "pile")
            && let Some(file) = CacheFile::read(path)?
            && file.info.uid() == uid
            && file.removable(open)
        {
            found.push(Candidate {
                what: What::Bun,
                group: staging.clone(),
                eligible_at: file.info.modified()? + keep.files(),
                size: file.info.blocks().saturating_mul(512),
                found: Found::Pile(file),
            });
        }
    }
    Ok(())
}

fn superseded_archives(
    cache: &Path,
    mounted: &[Mount],
    uid: u32,
    open: &BTreeSet<PathBuf>,
    keep: Keep,
    found: &mut Vec<Candidate>,
) -> Result<()> {
    let dirs = paru_dirs(cache, mounted, uid)?;
    for package in paru_archives(&dirs, uid)? {
        if package.archive.removable(open) {
            found.push(Candidate {
                what: What::Paru,
                group: cache.join("paru/clone"),
                eligible_at: package.archive.info.modified()? + keep.files(),
                size: package.archive.info.blocks().saturating_mul(512),
                found: Found::Archive(Box::new(package)),
            });
        }
    }
    Ok(())
}

/// pnpm stores for store versions other than the one the installed pnpm
/// uses. A project that pins an older pnpm still uses its store; the 30 days
/// without a change keep that store while the project is active.
fn unused_pnpm_stores(home: &Path, cache: Option<&Path>) -> Vec<(What, PathBuf)> {
    let Some(current) = pnpm_store(home) else {
        return Vec::new();
    };
    let data = xdg_home("XDG_DATA_HOME", home, ".local/share");
    let mut stores = Vec::new();
    for root in [data.join("pnpm/store")]
        .into_iter()
        .chain(cache.map(|cache| cache.join("pnpm")))
    {
        // Compare resolved paths, so a symlinked home cannot hide the store in use.
        let Ok(entries) = root.canonicalize().and_then(fs::read_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let versioned = entry
                .file_name()
                .as_bytes()
                .strip_prefix(b"v")
                .is_some_and(|rest| !rest.is_empty() && rest.iter().all(u8::is_ascii_digit));
            // A store has a `files` folder; pnpm's metadata caches do not.
            if versioned
                && path.join("files").is_dir()
                && !current.starts_with(&path)
                && !path.starts_with(&current)
            {
                stores.push((What::Pnpm, path));
            }
        }
    }
    stores
}

fn unused_folder(
    what: What,
    path: &Path,
    mounted: &[Mount],
    uid: u32,
    keep: Keep,
    found: &mut Vec<Candidate>,
) -> Result<()> {
    if !on_writable_local_mount(path, mounted) || has_mount(path, mounted) || !owned_dir(path, uid)?
    {
        return Ok(());
    }
    let device = path.symlink_metadata()?.dev();
    let scan = tree_scan::scan(path, device, None, None, true)
        .with_context(|| format!("measure {}", path.display()))?;
    found.push(Candidate {
        what,
        group: path.to_owned(),
        eligible_at: scan.newest + keep.stores(),
        size: scan.size.unwrap_or_default(),
        found: Found::Folder {
            path: path.to_owned(),
            device,
        },
    });
    Ok(())
}

/// The folder npm caches downloads in, as its configuration says (npmrc
/// `cache=`, `npm_config_cache`), or npm's default when npm cannot say.
fn npm_cache(home: &Path) -> PathBuf {
    command_path(home, "npm", &["config", "get", "cache"]).unwrap_or_else(|| home.join(".npm"))
}

/// The store the installed pnpm uses, or `None` when pnpm cannot say: then
/// no store counts as unused.
fn pnpm_store(home: &Path) -> Option<PathBuf> {
    command_path(home, "pnpm", &["store", "path"])
}

/// The absolute path a command prints from HOME, resolved.
fn command_path(home: &Path, program: &str, args: &[&str]) -> Option<PathBuf> {
    let output = Command::new(program)
        .args(args)
        .current_dir(home)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|output| output.status.success())?;
    let path = PathBuf::from(OsString::from_vec(output.stdout.trim_ascii().to_vec()));
    path.is_absolute()
        .then(|| path.canonicalize().unwrap_or(path))
}

fn package_build() -> Result<Option<String>> {
    for entry in fs::read_dir("/proc")? {
        let entry = entry?;
        if !entry.file_name().as_bytes().iter().all(u8::is_ascii_digit) {
            continue;
        }
        if let Ok(name) = fs::read_to_string(entry.path().join("comm"))
            && matches!(
                name.trim_end(),
                "paru" | "yay" | "makepkg" | "pacman" | "paccache"
            )
        {
            return Ok(Some(name.trim_end().to_owned()));
        }
    }
    Ok(None)
}

fn paru_dirs(cache: &Path, mounts: &[Mount], uid: u32) -> Result<BTreeSet<PathBuf>> {
    let paru = cache.join("paru/clone");
    let mut dirs = BTreeSet::new();
    if on_writable_local_mount(&paru, mounts)
        && owned_dir(&cache.join("paru"), uid)?
        && owned_dir(&paru, uid)?
    {
        for entry in fs::read_dir(&paru)? {
            let dir = entry?.path();
            if !has_mount(&dir, mounts)
                && directory(&dir)?
                    .is_some_and(|info| info.uid() == uid && info.mode() & 0o300 == 0o300)
            {
                dirs.insert(dir);
            }
        }
    }
    Ok(dirs)
}

/// Archives a newer build of the same package and architecture superseded.
fn paru_archives(dirs: &BTreeSet<PathBuf>, uid: u32) -> Result<Vec<Superseded>> {
    let mut files = BTreeMap::new();
    for dir in dirs {
        for entry in fs::read_dir(dir)? {
            let path = entry?.path();
            if let Some(package) = package_key(&path)
                && let Some(file) = CacheFile::read(path.clone())?
                && file.info.uid() == uid
            {
                files.insert(path, (package, file));
            }
        }
    }
    if files.len() < 2 {
        return Ok(Vec::new());
    }

    // Let libalpm order versions (including epochs and pkgrel). NUL delimiting
    // keeps cache paths intact even if their directory names contain newlines.
    let mut input = BufWriter::new(tempfile::tempfile().context("open pacsort input")?);
    for path in files.keys() {
        input.write_all(path.as_os_str().as_bytes())?;
        input.write_all(&[0])?;
    }
    input.rewind()?;
    let input = input.into_inner()?;
    let output = Command::new("pacsort")
        .args(["--files", "--null", "--reverse"])
        .stdin(Stdio::from(input))
        .output();
    let output = match output {
        Err(error) if error.kind() == ErrorKind::NotFound => {
            eprintln!("Paru: skipped pruning because pacsort (pacman-contrib) is unavailable.");
            return Ok(Vec::new());
        }
        result => result.context("run pacsort for Paru archives")?,
    };
    ensure!(
        output.status.success(),
        "pacsort exited {}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr).trim_end()
    );

    let mut newest = BTreeMap::new();
    let mut archives = Vec::new();
    for path in output
        .stdout
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
    {
        let path = PathBuf::from(OsString::from_vec(path.to_vec()));
        let (key, file) = files
            .remove(&path)
            .context("unexpected path from pacsort")?;
        let first = match newest.entry(key) {
            Entry::Vacant(slot) => {
                slot.insert(path);
                continue;
            }
            Entry::Occupied(slot) => slot,
        };
        let mut signature = path.into_os_string();
        signature.push(".sig");
        let signature = CacheFile::read(signature.into())?.filter(|sig| sig.info.uid() == uid);
        archives.push(Superseded {
            archive: file,
            signature,
            newest: first.get().clone(),
        });
    }
    ensure!(files.is_empty(), "pacsort omitted package paths");
    Ok(archives)
}

fn package_key(path: &Path) -> Option<(PathBuf, Vec<u8>, Vec<u8>)> {
    let name = path.file_name()?.as_bytes();
    let mut parts = name.rsplitn(4, |byte| *byte == b'-');
    let mut suffix = parts.next()?.splitn(2, |byte| *byte == b'.');
    let arch = suffix.next()?;
    let extension = suffix.next()?;
    if !matches!(
        extension,
        b"pkg.tar"
            | b"pkg.tar.zst"
            | b"pkg.tar.xz"
            | b"pkg.tar.gz"
            | b"pkg.tar.bz2"
            | b"pkg.tar.lrz"
            | b"pkg.tar.lzo"
            | b"pkg.tar.Z"
            | b"pkg.tar.lz4"
            | b"pkg.tar.lz"
    ) || arch.is_empty()
        || parts.next()?.is_empty()
        || parts.next()?.is_empty()
    {
        return None;
    }
    let package = parts.next()?;
    let parent = path.parent()?.to_path_buf();
    (!package.is_empty()).then(|| (parent, package.to_vec(), arch.to_vec()))
}
