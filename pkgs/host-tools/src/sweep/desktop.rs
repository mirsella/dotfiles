//! What the Trash and cache cleanups share: local mounts, owned folders
//! and cache files removed only if nothing changed them since the check.

use crate::worktree_prune::{mount_path, process_paths};
use anyhow::{Context, Result};
use std::{
    collections::BTreeSet,
    env, fs,
    io::ErrorKind,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

pub(super) fn xdg_home(var: &str, home: &Path, fallback: &str) -> PathBuf {
    env::var_os(var)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| home.join(fallback))
}

/// The folder at `path`, or `None` when there is none to use. A mount point
/// can be a bind-mounted file, so a path below it is `NotADirectory`.
pub(super) fn directory(path: &Path) -> Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(info) => Ok(info.is_dir().then_some(info)),
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::NotFound | ErrorKind::NotADirectory | ErrorKind::PermissionDenied
            ) =>
        {
            Ok(None)
        }
        Err(error) => Err(error).with_context(|| format!("inspect {}", path.display())),
    }
}

pub(super) fn owned_dir(path: &Path, uid: u32) -> Result<bool> {
    Ok(directory(path)?.is_some_and(|info| info.uid() == uid))
}

pub(super) struct Mount {
    pub(super) path: PathBuf,
    pub(super) local_writable: bool,
}

pub(super) fn mounts() -> Result<Vec<Mount>> {
    // Tests swap in a mount table holding only their temporary home, so they
    // never reach the Trash of a real mounted drive.
    let table = std::env::var_os("SWEEP_MOUNTINFO")
        .map_or_else(|| PathBuf::from("/proc/self/mountinfo"), PathBuf::from);
    let rows = fs::read(&table).context("read mounts for desktop cleanup")?;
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

pub(super) fn on_writable_local_mount(path: &Path, mounts: &[Mount]) -> bool {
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

pub(super) fn has_mount(path: &Path, mounts: &[Mount]) -> bool {
    mounts.iter().any(|mount| mount.path.starts_with(path))
}

pub(super) struct CacheFile {
    pub(super) path: PathBuf,
    pub(super) info: fs::Metadata,
}

impl CacheFile {
    pub(super) fn read(path: PathBuf) -> Result<Option<Self>> {
        match fs::symlink_metadata(&path) {
            Ok(info) => Ok(info.is_file().then_some(Self { path, info })),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error).with_context(|| format!("inspect {}", path.display())),
        }
    }

    pub(super) fn removable(&self, open: &BTreeSet<PathBuf>) -> bool {
        // A hard-linked file may be open through another pathname.
        self.info.nlink() == 1 && !open.contains(&self.path)
    }

    pub(super) fn remove_if_unchanged(&self, open: &BTreeSet<PathBuf>) -> Result<bool> {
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

pub(super) fn open_cache_files() -> Result<BTreeSet<PathBuf>> {
    Ok(process_paths()?
        .into_iter()
        .filter(|process| process.open_file)
        .map(|process| process.path)
        .collect())
}

/// The effective user, who owns every Trash and cache this touches.
pub(super) fn uid() -> u32 {
    // SAFETY: geteuid has no arguments.
    unsafe { libc::geteuid() }
}
