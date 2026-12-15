//! Loose investigation notes and sources directly under a scratch root.
use super::{SAVE_LIMIT, label, publish_file};
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::SystemTime,
};

const MAX_FILES: usize = 256;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Source {
    digest: [u8; 32],
    stamp: Stamp,
}

impl Source {
    pub(crate) fn modified(&self) -> SystemTime {
        self.stamp.modified
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Stamp {
    size: u64,
    identity: (u64, u64),
    changed: (i64, i64),
    modified: SystemTime,
    executable: bool,
}

impl Stamp {
    fn read(meta: &fs::Metadata) -> Result<Self> {
        ensure!(meta.is_file(), "scratch source is no longer a regular file");
        Ok(Self {
            size: meta.len(),
            identity: (meta.dev(), meta.ino()),
            changed: (meta.ctime(), meta.ctime_nsec()),
            modified: meta.modified()?,
            executable: meta.mode() & 0o111 != 0,
        })
    }

    fn open(&self, path: &Path) -> Result<io::Take<fs::File>> {
        let file = fs::File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
            .with_context(|| format!("read {}", path.display()))?;
        ensure!(
            &Self::read(&file.metadata()?)? == self,
            "{} changed since inspection",
            path.display()
        );
        Ok(file.take(self.size + 1))
    }
}

pub(crate) type Files = BTreeMap<PathBuf, Source>;

fn source(name: &Path) -> bool {
    const EXTENSIONS: &[&str] = &[
        "c", "h", "cc", "cpp", "hpp", "rs", "go", "java", "kt", "swift", "py", "rb", "pl", "lua",
        "sh", "bash", "zsh", "fish", "nu", "js", "jsx", "ts", "tsx", "mjs", "html", "css", "sql",
        "nix", "toml", "yaml", "yml", "md", "txt", "patch", "diff", "cmake",
    ];
    if name.as_os_str().as_encoded_bytes().starts_with(b".") {
        return false;
    }
    matches!(
        name.to_str(),
        Some("Makefile" | "Justfile" | "Dockerfile" | "README")
    ) || name
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| EXTENSIONS.contains(&ext))
}

// Check the whole selection before hashing, so an oversized workspace costs
// only a metadata scan and the notice can name the largest file.
fn selection(root: &Path) -> Result<BTreeMap<PathBuf, Stamp>> {
    let mut selected = BTreeMap::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let name = PathBuf::from(entry.file_name());
        if !source(&name) || !entry.file_type()?.is_file() {
            continue;
        }
        ensure!(
            selected.len() < MAX_FILES,
            "more than {MAX_FILES} scratch source files"
        );
        selected.insert(name, Stamp::read(&entry.metadata()?)?);
    }
    let total: u128 = selected.values().map(|stamp| u128::from(stamp.size)).sum();
    if total > u128::from(SAVE_LIMIT) {
        let (name, largest) = selected.iter().max_by_key(|(_, stamp)| stamp.size).unwrap();
        anyhow::bail!(
            "scratch sources total {total} bytes, above the {} MiB recovery limit; largest: {} ({} bytes)",
            SAVE_LIMIT >> 20,
            name.to_string_lossy().escape_debug(),
            largest.size
        );
    }
    Ok(selected)
}

// A draft may appear or an earlier file may change while a large file streams.
fn verify_selection(root: &Path, expected: &Files) -> Result<()> {
    let current = selection(root)?;
    ensure!(
        current
            .iter()
            .eq(expected.iter().map(|(name, info)| (name, &info.stamp))),
        "scratch sources changed while reading {}",
        root.display()
    );
    Ok(())
}

pub(crate) fn inspect(root: &Path) -> Result<Files> {
    fingerprint(root, selection(root)?)
}

fn fingerprint(root: &Path, selected: BTreeMap<PathBuf, Stamp>) -> Result<Files> {
    let mut files = Files::new();
    for (name, stamp) in selected {
        let path = root.join(&name);
        let mut file = stamp.open(&path)?;
        let mut hash = Sha256::new();
        let read =
            io::copy(&mut file, &mut hash).with_context(|| format!("hash {}", path.display()))?;
        ensure!(
            read == stamp.size,
            "{} changed while reading",
            path.display()
        );
        let info = Source {
            digest: hash.finalize().into(),
            stamp,
        };
        files.insert(name, info);
    }
    verify_selection(root, &files)?;
    Ok(files)
}

pub(super) fn save(root: &Path, expected: &Files, directory: &Path) -> Result<PathBuf> {
    fs::create_dir_all(directory)?;
    let pending = tempfile::NamedTempFile::new_in(directory)?;
    let mut tar = tar::Builder::new(pending.as_file());
    // Stream each file once. Verify the bytes from the extracted archive below.
    for (name, info) in expected {
        let mut contents = info.stamp.open(&root.join(name))?;
        let mut header = tar::Header::new_gnu();
        header.set_mode(if info.stamp.executable { 0o700 } else { 0o600 });
        header.set_size(info.stamp.size);
        header.set_cksum();
        tar.append_data(&mut header, name, &mut contents)?;
        ensure!(
            contents.limit() == 1,
            "{} changed while archiving",
            name.display()
        );
    }
    tar.into_inner()?.sync_all()?;
    let check = tempfile::tempdir_in(directory)?;
    extract(pending.path(), check.path(), expected.len())?;
    let restored = inspect(check.path())?;
    for (name, info) in expected {
        ensure!(
            restored
                .get(name)
                .is_some_and(|copy| copy.digest == info.digest
                    && copy.stamp.executable == info.stamp.executable),
            "could not verify scratch source {}",
            name.display()
        );
    }
    verify_selection(root, expected)?;
    publish_file(pending.path(), directory, &label(root, root), "sources.tar")
}

pub(crate) fn extract(file: &Path, destination: &Path, count: usize) -> Result<()> {
    let mut archive = tar::Archive::new(fs::File::open(file)?);
    archive.set_overwrite(false);
    archive.set_preserve_mtime(false);
    let mut remaining = SAVE_LIMIT;
    let mut found = 0;
    for entry in archive.entries()? {
        let mut entry = entry?;
        let path = entry.path()?;
        ensure!(
            entry.header().entry_type().is_file()
                && path.file_name() == Some(path.as_os_str())
                && source(&path)
                && found < MAX_FILES,
            "unexpected scratch archive entry {}",
            path.display()
        );
        remaining = remaining
            .checked_sub(entry.size())
            .with_context(|| format!("scratch archive exceeds {} MiB", SAVE_LIMIT >> 20))?;
        ensure!(entry.unpack_in(destination)?, "unsafe scratch archive path");
        found += 1;
    }
    ensure!(
        found == count,
        "expected {count} scratch files, restored {found}"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn final_fingerprint_rejects_a_draft_added_after_enumeration() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        fs::write(root.join("strings.txt"), "dump")?;
        let selected = selection(root)?;
        fs::write(root.join("issue.md"), "new draft")?;
        let error = fingerprint(root, selected).unwrap_err();
        assert!(
            error.to_string().contains("scratch sources changed"),
            "{error}"
        );
        Ok(())
    }
}
