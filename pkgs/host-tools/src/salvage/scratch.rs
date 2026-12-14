//! Loose investigation notes and sources directly under a scratch root.
use super::{label, publish_file};
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::SystemTime,
};

const LIMIT: u64 = 4 << 20;
const MAX_FILES: usize = 256;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Source {
    digest: [u8; 32],
    executable: bool,
    pub(crate) modified: SystemTime,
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

pub(crate) fn inspect(root: &Path) -> Result<Files> {
    collect(root, |_, _, _| Ok(()))
}

fn collect(
    root: &Path,
    mut visit: impl FnMut(&Path, &Source, &[u8]) -> Result<()>,
) -> Result<Files> {
    let mut files = Files::new();
    let mut remaining = LIMIT;
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let name = PathBuf::from(entry.file_name());
        if !source(&name) || !entry.file_type()?.is_file() {
            continue;
        }
        ensure!(
            files.len() < MAX_FILES,
            "more than {MAX_FILES} scratch source files"
        );
        let file = fs::File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(entry.path())
            .with_context(|| format!("read {}", entry.path().display()))?;
        let meta = file.metadata()?;
        ensure!(
            meta.is_file(),
            "{} is no longer a file",
            entry.path().display()
        );
        let mut bytes = Vec::new();
        file.take(remaining + 1).read_to_end(&mut bytes)?;
        remaining = remaining
            .checked_sub(bytes.len() as u64)
            .context("scratch source files exceed the 4 MiB recovery limit")?;
        ensure!(
            bytes.len() as u64 == meta.len(),
            "{} changed while reading",
            entry.path().display()
        );
        let info = Source {
            digest: Sha256::digest(&bytes).into(),
            executable: meta.mode() & 0o111 != 0,
            modified: meta.modified()?,
        };
        visit(&name, &info, &bytes)?;
        files.insert(name, info);
    }
    Ok(files)
}

pub(super) fn save(root: &Path, expected: &Files, directory: &Path) -> Result<PathBuf> {
    fs::create_dir_all(directory)?;
    let pending = tempfile::NamedTempFile::new_in(directory)?;
    let mut tar = tar::Builder::new(pending.as_file());
    let actual = collect(root, |name, info, bytes| {
        let mut header = tar::Header::new_gnu();
        header.set_mode(if info.executable { 0o700 } else { 0o600 });
        header.set_size(bytes.len() as u64);
        header.set_cksum();
        tar.append_data(&mut header, name, bytes)?;
        Ok(())
    })?;
    ensure!(
        &actual == expected,
        "scratch sources changed during recovery"
    );
    tar.into_inner()?.sync_all()?;
    let check = tempfile::tempdir_in(directory)?;
    extract(pending.path(), check.path(), expected.len())?;
    let restored = inspect(check.path())?;
    for (name, info) in expected {
        ensure!(
            restored.get(name).is_some_and(
                |copy| copy.digest == info.digest && copy.executable == info.executable
            ),
            "could not verify scratch source {}",
            name.display()
        );
    }
    publish_file(pending.path(), directory, &label(root, root), "sources.tar")
}

pub(crate) fn extract(file: &Path, destination: &Path, count: usize) -> Result<()> {
    let mut archive = tar::Archive::new(fs::File::open(file)?);
    archive.set_overwrite(false);
    archive.set_preserve_mtime(false);
    let mut remaining = LIMIT;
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
            .context("scratch archive exceeds 4 MiB")?;
        ensure!(entry.unpack_in(destination)?, "unsafe scratch archive path");
        found += 1;
    }
    ensure!(
        found == count,
        "expected {count} scratch files, restored {found}"
    );
    Ok(())
}
