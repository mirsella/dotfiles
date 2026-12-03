use super::{Prune, confirm, cutoff, human_size, lock, state_dir};
use crate::worktree_prune::{mount_path, process_paths};
use anyhow::{Context, Result, ensure};
use std::{
    collections::{BTreeMap, BTreeSet, btree_map::Entry},
    env,
    ffi::OsString,
    fs,
    io::{BufWriter, ErrorKind, Seek, Write},
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::MetadataExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::SystemTime,
};

const DAYS: u64 = 7;

fn xdg_home(var: &str, home: &Path, fallback: &str) -> PathBuf {
    env::var_os(var)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| home.join(fallback))
}

fn directory(path: &Path) -> Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(info) => Ok(info.is_dir().then_some(info)),
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::NotFound | ErrorKind::PermissionDenied
            ) =>
        {
            Ok(None)
        }
        Err(error) => Err(error).with_context(|| format!("inspect {}", path.display())),
    }
}

fn owned_dir(path: &Path, uid: u32) -> Result<bool> {
    Ok(directory(path)?.is_some_and(|info| info.uid() == uid))
}

struct Mount {
    path: PathBuf,
    local_writable: bool,
}

fn mounts() -> Result<Vec<Mount>> {
    let rows = fs::read("/proc/self/mountinfo").context("read mounts for desktop cleanup")?;
    rows.split(|&byte| byte == b'\n')
        .filter(|line| !line.is_empty())
        .map(|line| {
            let mut fields = line.split(|&byte| byte == b' ').skip(4);
            let path = mount_path(fields.next().context("missing mount path")?)?;
            let mut options = fields
                .next()
                .context("missing mount options")?
                .split(|&b| b == b',');
            let mut filesystem = fields.skip_while(|field| *field != b"-").skip(1);
            let kind = filesystem.next().context("missing filesystem type")?;
            let source = filesystem.next().context("missing mount source")?;
            let local = matches!(
                kind,
                b"btrfs"
                    | b"ext2"
                    | b"ext3"
                    | b"ext4"
                    | b"xfs"
                    | b"f2fs"
                    | b"vfat"
                    | b"exfat"
                    | b"ntfs3"
                    | b"fuseblk"
            ) && source.starts_with(b"/dev/");
            Ok(Mount {
                path,
                local_writable: (local || kind == b"zfs") && options.any(|option| option == b"rw"),
            })
        })
        .collect()
}

fn on_writable_local_mount(path: &Path, mounts: &[Mount]) -> bool {
    let Some(covering) = mounts
        .iter()
        .filter(|mount| path.starts_with(&mount.path))
        .max_by_key(|mount| mount.path.as_os_str().len())
    else {
        return false;
    };
    mounts
        .iter()
        .filter(|mount| mount.path == covering.path)
        .all(|mount| mount.local_writable)
}

fn has_mount(path: &Path, mounts: &[Mount]) -> bool {
    mounts.iter().any(|mount| mount.path.starts_with(path))
}

fn trash_dirs(home: &Path, mounts: &[Mount], uid: u32) -> Result<Vec<(PathBuf, u64, u64)>> {
    let data = xdg_home("XDG_DATA_HOME", home, ".local/share");
    let mut candidates = BTreeSet::new();
    if on_writable_local_mount(&data, mounts) && directory(&data)?.is_some() {
        let data = data.canonicalize()?;
        if on_writable_local_mount(&data, mounts) {
            candidates.insert(data.join("Trash"));
        }
    }
    for mount in mounts.iter().filter(|mount| mount.local_writable) {
        if !on_writable_local_mount(&mount.path, mounts) {
            continue;
        }
        candidates.insert(mount.path.join(format!(".Trash-{uid}")));
        let shared = mount.path.join(".Trash");
        if on_writable_local_mount(&shared, mounts)
            && directory(&shared)?.is_some_and(|info| {
                info.mode() & libc::S_ISVTX != 0 && (info.uid() == 0 || info.uid() == uid)
            })
        {
            candidates.insert(shared.join(uid.to_string()));
        }
    }

    let mut found = Vec::new();
    for path in candidates {
        // gtrash recursively removes directories; never cross a submount.
        if has_mount(&path, mounts) {
            eprintln!(
                "Skipping Trash with a mount at or below {}.",
                path.display()
            );
            continue;
        }
        if let Some(info) = directory(&path)?
            && info.uid() == uid
            && owned_dir(&path.join("files"), uid)?
            && owned_dir(&path.join("info"), uid)?
        {
            found.push((path, info.dev(), info.ino()));
        }
    }
    Ok(found)
}

fn gtrash(dir: &Path, prune: bool) -> Command {
    let mut command = Command::new("gtrash");
    // Keep an explicit XDG scope even when the interactive CLI has an override.
    command
        .env_remove("GTRASH_HOME_TRASH_DIR")
        .arg(if prune { "prune" } else { "find" })
        .arg("--trash-dir")
        .arg(dir)
        .arg(if prune { "--day" } else { "--day-old" })
        .arg(DAYS.to_string());
    if prune {
        command.arg("--force");
    } else {
        command.arg("--show-trashpath");
    }
    command
}

pub(super) fn trash(home: &Path, mode: Prune) -> Result<()> {
    let _lock = lock(&state_dir(home))?;
    // SAFETY: geteuid has no arguments.
    let uid = unsafe { libc::geteuid() };
    let dirs = trash_dirs(home, &mounts()?, uid)?;
    if !mode.yes {
        let mut found = false;
        for (dir, _, _) in &dirs {
            let output = gtrash(dir, false).output().context("start gtrash find")?;
            let stderr = output.stderr.trim_ascii_end();
            if output.status.code() == Some(1)
                && output.stdout.is_empty()
                && let Some(warnings) = stderr
                    .strip_suffix(b"gtrash: error: not found: trashed files")
                    .filter(|prefix| prefix.is_empty() || prefix.ends_with(b"\n"))
            {
                std::io::stderr().write_all(warnings)?;
                continue;
            }
            std::io::stderr().write_all(&output.stderr)?;
            ensure!(
                output.status.success(),
                "gtrash find failed for {}",
                dir.display()
            );
            std::io::stdout().write_all(&output.stdout)?;
            found = true;
        }
        if !found {
            println!("No Trash entries at least {DAYS} days old.");
            return Ok(());
        }
        if mode.dry_run
            || !confirm(&format!(
                "Permanently remove Trash entries at least {DAYS} days old?"
            ))?
        {
            return Ok(());
        }
    }
    // Discover again after prompting, in case the user unmounted a drive.
    for current in trash_dirs(home, &mounts()?, uid)? {
        if !dirs.contains(&current) {
            continue;
        }
        let (dir, _, _) = current;
        let status = gtrash(&dir, true).status().context("start gtrash prune")?;
        ensure!(
            status.success(),
            "gtrash prune failed for {}",
            dir.display()
        );
    }
    Ok(())
}

pub(super) fn auto(home: &Path) -> Result<()> {
    let unattended = || Prune {
        yes: true,
        dry_run: false,
    };
    match (trash(home, unattended()), caches(home, unattended())) {
        (Err(trash), Err(caches)) => {
            eprintln!("Trash: {trash:#}");
            Err(caches.context("cache maintenance"))
        }
        (trash, caches) => trash
            .context("Trash maintenance")
            .and(caches.context("cache maintenance")),
    }
}

struct CacheFile {
    path: PathBuf,
    info: fs::Metadata,
}

struct Superseded {
    archive: CacheFile,
    signature: Option<CacheFile>,
    newest: PathBuf,
}

impl CacheFile {
    fn read(path: PathBuf) -> Result<Option<Self>> {
        match fs::symlink_metadata(&path) {
            Ok(info) => Ok(info.is_file().then_some(Self { path, info })),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error).with_context(|| format!("inspect {}", path.display())),
        }
    }

    fn removable(&self, open: &BTreeSet<PathBuf>) -> bool {
        // A hard-linked file may be open through another pathname.
        self.info.nlink() == 1 && !open.contains(&self.path)
    }

    fn remove_if_unchanged(&self, open: &BTreeSet<PathBuf>) -> Result<bool> {
        if !self.removable(open) {
            return Ok(false);
        }
        let Some(current) = Self::read(self.path.clone())? else {
            return Ok(false);
        };
        let previous = &self.info;
        let current = &current.info;
        if current.uid() != previous.uid()
            || current.dev() != previous.dev()
            || current.ino() != previous.ino()
            || current.nlink() != 1
            || current.modified()? != previous.modified()?
            || current.ctime() != previous.ctime()
            || current.ctime_nsec() != previous.ctime_nsec()
        {
            return Ok(false);
        }
        match fs::remove_file(&self.path) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error).with_context(|| format!("remove {}", self.path.display())),
        }
    }
}

fn open_cache_files() -> Result<BTreeSet<PathBuf>> {
    Ok(process_paths()?
        .into_iter()
        .filter(|process| process.open_file)
        .map(|process| process.path)
        .collect())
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

pub(super) fn caches(home: &Path, mode: Prune) -> Result<()> {
    let state = state_dir(home);
    let _lock = lock(&state)?;
    let cache = xdg_home("XDG_CACHE_HOME", home, ".cache");
    let cache = match cache.canonicalize() {
        Ok(cache) => cache,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error).with_context(|| format!("resolve {}", cache.display())),
    };
    let mounted = mounts()?;
    if !on_writable_local_mount(&cache, &mounted) {
        println!(
            "Skipping caches outside writable local storage: {}",
            cache.display()
        );
        return Ok(());
    }
    // SAFETY: geteuid has no arguments.
    let uid = unsafe { libc::geteuid() };
    let before = cutoff(SystemTime::now(), DAYS)?;
    let open = open_cache_files()?;
    let staging = cache.join("bun/@t@");
    let bun_is_local = |mounts: &[Mount]| -> Result<bool> {
        Ok(on_writable_local_mount(&staging, mounts)
            && owned_dir(&cache.join("bun"), uid)?
            && owned_dir(&staging, uid)?)
    };
    let mut piles = Vec::new();
    if bun_is_local(&mounted)? {
        for entry in fs::read_dir(&staging)? {
            let path = entry?.path();
            if path.extension().is_some_and(|ext| ext == "pile")
                && let Some(file) = CacheFile::read(path)?
                && file.info.uid() == uid
                && file.info.modified()? <= before
                && file.removable(&open)
            {
                piles.push(file);
            }
        }
        println!(
            "Bun: {} staging files older than {DAYS} days ({} in file blocks).",
            piles.len(),
            human_size(
                piles
                    .iter()
                    .map(|file| file.info.blocks())
                    .sum::<u64>()
                    .saturating_mul(512)
            )
        );
    }

    let mut archives = paru_archives(&paru_dirs(&cache, &mounted, uid)?, before, uid, &state)?;
    archives.retain(|package| package.archive.removable(&open));
    if !mode.yes
        && !archives.is_empty()
        && let Some(process) = package_build()?
    {
        println!("Paru: skipped pruning while {process} is running.");
        archives.clear();
    }
    if piles.is_empty() && archives.is_empty() {
        return Ok(());
    }
    if !mode.yes {
        for package in &archives {
            println!("Paru: {}", package.archive.path.display());
        }
        if mode.dry_run || !confirm("Prune these caches?")? {
            return Ok(());
        }
    }

    let mounted = mounts()?;
    let open = open_cache_files()?;
    if !piles.is_empty() && bun_is_local(&mounted)? {
        let mut removed = 0;
        for file in piles {
            removed += usize::from(file.remove_if_unchanged(&open)?);
        }
        println!("Bun: removed {removed} stale staging files.");
    }
    if !archives.is_empty() {
        if let Some(process) = package_build()? {
            println!("Paru: skipped pruning while {process} is running.");
            return Ok(());
        }
        let dirs = paru_dirs(&cache, &mounted, uid)?;
        let mut removed = 0;
        for package in archives {
            if !package
                .archive
                .path
                .parent()
                .is_some_and(|dir| dirs.contains(dir))
                || CacheFile::read(package.newest)?.is_none()
                || !package.archive.remove_if_unchanged(&open)?
            {
                continue;
            }
            removed += 1;
            if let Some(signature) = package.signature {
                signature.remove_if_unchanged(&open)?;
            }
        }
        println!("Paru: removed {removed} superseded package archives.");
    }
    Ok(())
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

fn paru_archives(
    dirs: &BTreeSet<PathBuf>,
    before: SystemTime,
    uid: u32,
    state: &Path,
) -> Result<Vec<Superseded>> {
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
    let mut input = BufWriter::new(tempfile::tempfile_in(state).context("open pacsort input")?);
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
        if file.info.modified()? > before {
            continue;
        }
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
