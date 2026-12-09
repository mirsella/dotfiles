//! Desktop Trash: entries trashed at least seven days ago, removed the way
//! the freedesktop.org Trash specification describes. That means the
//! `files/` entry, its `info/*.trashinfo` record, and its line in the
//! `directorysizes` cache. Sweep covers the home Trash and each local
//! writable mount's `.Trash-$UID` or sticky `.Trash/$UID`, and never crosses
//! into another filesystem.

use super::{
    Item, What,
    desktop::{
        Mount, directory, has_mount, mounts, on_writable_local_mount, owned_dir, uid, xdg_home,
    },
};
use crate::{salvage, tree_scan};
use anyhow::{Context, Result};
use chrono::{Local, NaiveDateTime};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fs,
    io::{ErrorKind, Write},
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::MetadataExt,
    },
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

/// Days an entry stays in the Trash.
pub(super) const DAYS: u64 = 7;
const INFO: &str = ".trashinfo";

/// One trashed file or folder.
struct Entry {
    /// The Trash folder, with `files/` and `info/`.
    trash: PathBuf,
    device: u64,
    name: OsString,
    deleted: SystemTime,
}

impl Entry {
    fn file(&self) -> PathBuf {
        self.trash.join("files").join(&self.name)
    }

    fn info(&self) -> PathBuf {
        let mut name = self.name.clone();
        name.push(INFO);
        self.trash.join("info").join(name)
    }
}

/// The Trash entries, each due `keep` after it was trashed.
pub(super) fn items(home: &Path, keep: Option<Duration>) -> Result<Vec<Item>> {
    let keep = keep.unwrap_or(Duration::from_secs(DAYS * 86_400));
    let mut items = Vec::new();
    for entry in entries(home)? {
        let path = entry.file();
        // An entry whose file is gone still has its record to drop.
        let size = match path.symlink_metadata() {
            Ok(info) if info.is_dir() => tree_scan::scan(&path, entry.device, None, None, true)
                .with_context(|| format!("measure {}", path.display()))?
                .size
                .unwrap_or_default(),
            Ok(info) => info.blocks().saturating_mul(512),
            Err(error) if error.kind() == ErrorKind::NotFound => 0,
            Err(error) => return Err(error).with_context(|| format!("inspect {}", path.display())),
        };
        items.push(Item {
            what: What::Trash,
            group: entry.trash,
            eligible_at: entry.deleted + keep,
            size,
        });
    }
    Ok(items)
}

/// Remove the entries in each Trash folder due by its limit, `keep` after
/// they were trashed. Returns how many went.
pub(super) fn remove(
    home: &Path,
    keep: Option<Duration>,
    limit: impl Fn(&Path) -> Option<SystemTime>,
) -> Result<usize> {
    let keep = keep.unwrap_or(Duration::from_secs(DAYS * 86_400));
    let mut removed: BTreeMap<PathBuf, BTreeSet<OsString>> = BTreeMap::new();
    let mut failures = Vec::new();
    for entry in entries(home)? {
        if limit(&entry.trash).is_none_or(|limit| entry.deleted + keep > limit) {
            continue;
        }
        match remove_entry(&entry) {
            Ok(()) => {
                removed
                    .entry(entry.trash.clone())
                    .or_default()
                    .insert(entry.name);
            }
            Err(error) => failures.push(format!("{}: {error:#}", entry.file().display())),
        }
    }
    for (trash, names) in &removed {
        if let Err(error) = forget_sizes(trash, names) {
            failures.push(format!("{}: {error:#}", trash.display()));
        }
    }
    anyhow::ensure!(failures.is_empty(), "{}", failures.join("\n"));
    Ok(removed.values().map(BTreeSet::len).sum())
}

/// The file first, so a failure leaves the record that explains it.
fn remove_entry(entry: &Entry) -> Result<()> {
    let file = entry.file();
    match file.symlink_metadata() {
        Ok(info) if info.dev() != entry.device => {
            anyhow::bail!("on another filesystem than its Trash")
        }
        Ok(info) if info.is_dir() => salvage::remove_dir_all_parallel(&file)?,
        Ok(_) => fs::remove_file(&file)?,
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    match fs::remove_file(entry.info()) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(error.into()),
        _ => Ok(()),
    }
}

/// Drop removed folders from the Trash's `directorysizes` cache, whose lines
/// read `SIZE MTIME NAME` with NAME percent-encoded.
fn forget_sizes(trash: &Path, names: &BTreeSet<OsString>) -> Result<()> {
    let path = trash.join("directorysizes");
    let text = match fs::read(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    let kept: Vec<&[u8]> = text
        .split(|&byte| byte == b'\n')
        .filter(|line| {
            let name = line.splitn(3, |&byte| byte == b' ').nth(2);
            !name.is_some_and(|name| names.contains(&OsString::from_vec(decode(name))))
        })
        .collect();
    let kept = kept.join(&b'\n');
    if kept == text {
        return Ok(());
    }
    let mut file = tempfile::NamedTempFile::new_in(trash)?;
    file.write_all(&kept)?;
    file.persist(&path)?;
    Ok(())
}

/// Percent-decoding, leaving malformed escapes as they are.
fn decode(text: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    let mut rest = text;
    while let Some((&byte, tail)) = rest.split_first() {
        let hex = tail
            .get(..2)
            .and_then(|hex| std::str::from_utf8(hex).ok())
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        match (byte, hex) {
            (b'%', Some(value)) => {
                out.push(value);
                rest = &tail[2..];
            }
            _ => {
                out.push(byte);
                rest = tail;
            }
        }
    }
    out
}

/// When the record says the entry was trashed, as local time.
fn deletion_date(record: &[u8]) -> Option<SystemTime> {
    let text = std::str::from_utf8(record).ok()?;
    let value = text
        .lines()
        .find_map(|line| line.trim().strip_prefix("DeletionDate="))?;
    let time = NaiveDateTime::parse_from_str(value.trim(), "%Y-%m-%dT%H:%M:%S").ok()?;
    Some(time.and_local_timezone(Local).earliest()?.into())
}

/// Every entry with a readable record, in the Trash folders this user owns.
fn entries(home: &Path) -> Result<Vec<Entry>> {
    let mut found = Vec::new();
    for (trash, device) in trash_dirs(home, &mounts()?, uid())? {
        let info = trash.join("info");
        for record in fs::read_dir(&info).with_context(|| format!("list {}", info.display()))? {
            let record = record?;
            let file_name = record.file_name();
            // `.trashinfo` alone, `..trashinfo` or `...trashinfo` would name
            // `files/` itself or the Trash folder.
            let Some(name) = file_name
                .as_bytes()
                .strip_suffix(INFO.as_bytes())
                .filter(|name| !matches!(*name, b"" | b"." | b".."))
            else {
                continue;
            };
            // A record without a date is not one sweep can age.
            let Some(deleted) = fs::read(record.path())
                .ok()
                .and_then(|text| deletion_date(&text))
            else {
                continue;
            };
            found.push(Entry {
                trash: trash.clone(),
                device,
                name: OsString::from_vec(name.to_vec()),
                deleted,
            });
        }
    }
    Ok(found)
}

/// The Trash folders this user owns on local writable mounts, with their device.
fn trash_dirs(home: &Path, mounts: &[Mount], uid: u32) -> Result<Vec<(PathBuf, u64)>> {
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
        // Removal recurses into folders; never cross a submount.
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
            found.push((path, info.dev()));
        }
    }
    Ok(found)
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_and_size_cache_names_decode() {
        assert_eq!(decode(b"a%20b%zz%"), b"a b%zz%");
        let date = deletion_date(b"[Trash Info]\nPath=/x\nDeletionDate=2026-12-01T10:00:00\n");
        assert!(date.is_some());
        assert_eq!(deletion_date(b"[Trash Info]\nPath=/x\n"), None);
    }
}
