//! Working files of a linked checkout whose Git registration is gone. Git can
//! no longer tell which files were committed, so save all of them.
use super::{
    label, publish_file,
    scratch::{Stamp, check_size},
};
use crate::tree_scan;
use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::{OsStr, OsString},
    fs,
    io::{self, Seek},
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::{MetadataExt, PermissionsExt, symlink},
    },
    path::{Component, Path, PathBuf},
    time::SystemTime,
};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Item {
    Directory { mode: u32 },
    File(Stamp),
    Link(PathBuf),
}

/// What a checkout holds, by path relative to it.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
struct Selection {
    items: BTreeMap<PathBuf, Item>,
    /// Package caches, disposable scratch, and checkouts and bare repositories
    /// that are inspected on their own.
    skipped: BTreeSet<PathBuf>,
}

impl Selection {
    fn files(&self) -> impl Iterator<Item = (&PathBuf, &Stamp)> + Clone {
        self.items.iter().filter_map(|(path, item)| match item {
            Item::File(stamp) => Some((path, stamp)),
            _ => None,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Files {
    selection: Selection,
    digests: BTreeMap<PathBuf, [u8; 32]>,
    discard_scratch: bool,
}

impl Files {
    pub(crate) fn is_empty(&self) -> bool {
        self.selection.items.is_empty()
    }

    pub(crate) fn skipped(&self) -> impl Iterator<Item = &Path> {
        self.selection.skipped.iter().map(PathBuf::as_path)
    }

    /// Whether `checkout` still holds exactly these files.
    pub(crate) fn unchanged(&self, checkout: &Path) -> Result<bool> {
        Ok(inspect(checkout, self.discard_scratch)? == *self)
    }

    pub(crate) fn newest(&self) -> Option<(SystemTime, &Path)> {
        self.selection
            .files()
            .map(|(path, stamp)| (stamp.modified, path.as_path()))
            .max()
    }

    /// Whether `copy` has the same paths, contents, modes and link targets.
    fn same_contents(&self, copy: &Self) -> bool {
        self.digests == copy.digests
            && self.selection.items.len() == copy.selection.items.len()
            && self.selection.items.iter().all(|(path, item)| {
                match (item, copy.selection.items.get(path)) {
                    (Item::File(stamp), Some(Item::File(copy))) => stamp.mode == copy.mode,
                    (item, Some(copy)) => item == copy,
                    (_, None) => false,
                }
            })
    }
}

/// A directory whose contents this archive leaves to other rules.
fn skipped(directory: &Path) -> Result<bool> {
    let info = |name| match directory.join(name).symlink_metadata() {
        Ok(info) => Ok(Some(info)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("inspect {}", directory.display())),
    };
    if directory
        .file_name()
        .is_some_and(|name| name == "node_modules")
        || (info("CACHEDIR.TAG")?.is_some_and(|tag| tag.is_file())
            && tree_scan::cache_tag(&directory.join("CACHEDIR.TAG")))
    {
        return Ok(true);
    }
    // A bare repository, as the scan recognizes it. Saving its worktrees' edits
    // writes to it, so its files would not match what was inspected.
    if info("HEAD")?.is_some_and(|head| head.is_file() || head.is_symlink())
        && info("objects")?.is_some_and(|objects| objects.is_dir() || objects.is_symlink())
        && info("refs")?.is_some_and(|refs| refs.is_dir() || refs.is_symlink())
    {
        return Ok(true);
    }
    // The scan ignores an empty marker in a cache, so it is not a checkout here.
    Ok(info(".git")?.is_some_and(|git| !git.is_file() || git.len() > 0))
}

// Check sizes before hashing, so an oversized checkout costs only metadata.
fn selection(root: &Path, discard_scratch: bool) -> Result<Selection> {
    let mut found = Selection::default();
    let mut pending = vec![PathBuf::new()];
    while let Some(directory) = pending.pop() {
        let absolute = root.join(&directory);
        for entry in
            fs::read_dir(&absolute).with_context(|| format!("read {}", absolute.display()))?
        {
            let entry = entry?;
            let path = directory.join(entry.file_name());
            if path == Path::new(".git") {
                continue;
            }
            let info = entry.metadata()?;
            let item = if info.is_dir() {
                if (discard_scratch && path == Path::new(".scratch")) || skipped(&entry.path())? {
                    found.skipped.insert(path);
                    continue;
                }
                pending.push(path.clone());
                Item::Directory {
                    mode: info.mode() & 0o777,
                }
            } else if info.is_symlink() {
                Item::Link(fs::read_link(entry.path())?)
            } else {
                ensure!(
                    info.is_file(),
                    "{} is not a regular file, directory or symlink",
                    entry.path().display()
                );
                Item::File(Stamp::read(&info)?)
            };
            found.items.insert(path, item);
        }
    }
    check_size("its files", found.files())?;
    Ok(found)
}

/// `discard_scratch` leaves out the root `.scratch/`, as for any other linked
/// worktree that is a workspace of its own.
pub(crate) fn inspect(root: &Path, discard_scratch: bool) -> Result<Files> {
    let selection = selection(root, discard_scratch)?;
    let digests = selection
        .files()
        .map(|(path, stamp)| Ok((path.clone(), stamp.digest(&root.join(path))?)))
        .collect::<Result<_>>()?;
    let files = Files {
        selection,
        digests,
        discard_scratch,
    };
    verify_selection(root, &files)?;
    Ok(files)
}

fn verify_selection(root: &Path, files: &Files) -> Result<()> {
    ensure!(
        selection(root, files.discard_scratch)? == files.selection,
        "{} changed while sweep read it",
        root.display()
    );
    Ok(())
}

fn digest(file: &mut fs::File) -> Result<String> {
    let mut hash = Sha256::new();
    file.rewind()?;
    io::copy(file, &mut hash)?;
    file.rewind()?;
    Ok(format!("{:x}", hash.finalize()))
}

fn write(root: &Path, files: &Files, output: &fs::File) -> Result<()> {
    let mut tar = tar::Builder::new(output);
    for (path, item) in &files.selection.items {
        let mut header = tar::Header::new_gnu();
        header.set_size(0);
        match item {
            Item::Directory { mode } => {
                header.set_entry_type(tar::EntryType::Directory);
                header.set_mode(*mode);
                tar.append_data(&mut header, path, io::empty())?;
            }
            Item::Link(target) => {
                header.set_entry_type(tar::EntryType::Symlink);
                header.set_mode(0o777);
                let target = target.as_os_str().as_bytes();
                // `append_link` would normalize a short target such as `./x`.
                if target.len() <= 100 {
                    header.set_link_name_literal(target)?;
                    tar.append_data(&mut header, path, io::empty())?;
                } else {
                    tar.append_link(&mut header, path, OsStr::from_bytes(target))?;
                }
            }
            Item::File(stamp) => {
                stamp.append(&mut tar, root, path, stamp.mode)?;
            }
        }
    }
    tar.into_inner()?.sync_all()?;
    Ok(())
}

/// Archive the files, and publish the archive only once an extracted copy
/// matches and the checkout still holds what was inspected.
pub(super) fn save(
    workspace: &Path,
    checkout: &Path,
    files: &Files,
    directory: &Path,
) -> Result<(PathBuf, String)> {
    fs::create_dir_all(directory)?;
    let mut pending = tempfile::NamedTempFile::new_in(directory)?;
    write(checkout, files, pending.as_file())?;
    let sha256 = digest(pending.as_file_mut())?;
    let check = tempfile::tempdir_in(directory)?;
    let copy = check.path().join("files");
    let verified = extract(pending.path(), &copy, &sha256)
        .and_then(|()| inspect(&copy, false))
        .and_then(|restored| {
            ensure!(
                files.same_contents(&restored),
                "the archive of {} does not match its files",
                checkout.display()
            );
            Ok(())
        });
    // Read-only directories would keep the temporary copy from being deleted.
    for (path, item) in &files.selection.items {
        let path = copy.join(path);
        if matches!(item, Item::Directory { .. }) && path.is_dir() {
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
        }
    }
    verified?;
    verify_selection(checkout, files)?;
    let file = publish_file(
        pending.path(),
        directory,
        &label(workspace, checkout),
        "files.tar",
    )?;
    Ok((file, sha256))
}

/// Unpack into `destination`, which must not exist yet.
pub(crate) fn extract(file: &Path, destination: &Path, sha256: &str) -> Result<()> {
    let mut source = fs::File::open(file)?;
    ensure!(
        digest(&mut source)? == sha256,
        "{} is damaged: its checksum changed since it was saved",
        file.display()
    );
    fs::create_dir(destination)
        .with_context(|| format!("create new directory {}", destination.display()))?;
    let mut archive = tar::Archive::new(source);
    // Links go last, so no file is written through one. Directory modes go
    // after their contents, since a directory can be read-only.
    let mut links = Vec::new();
    let mut directories = Vec::new();
    for entry in archive.entries()? {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        ensure!(
            path.components()
                .all(|component| matches!(component, Component::Normal(_))),
            "unsafe archive path {}",
            path.display()
        );
        let target = destination.join(&path);
        let mode = entry.header().mode()? & 0o777;
        match entry.header().entry_type() {
            tar::EntryType::Directory => {
                fs::create_dir(&target)?;
                directories.push((target, mode));
            }
            tar::EntryType::Symlink => {
                let link = entry.link_name_bytes().context("symlink has no target")?;
                links.push((OsString::from_vec(link.into_owned()), target));
            }
            tar::EntryType::Regular => {
                let size = entry.size();
                let mut output = fs::File::create_new(&target)
                    .with_context(|| format!("create {}", target.display()))?;
                ensure!(
                    io::copy(&mut entry, &mut output)? == size,
                    "{} is truncated",
                    path.display()
                );
                output.set_permissions(fs::Permissions::from_mode(mode))?;
            }
            kind => bail!("unexpected archive entry {} ({kind:?})", path.display()),
        }
    }
    for (link, target) in links {
        symlink(link, target)?;
    }
    for (directory, mode) in directories.into_iter().rev() {
        fs::set_permissions(directory, fs::Permissions::from_mode(mode))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_checkout_changed_after_inspection_is_not_published() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let checkout = temp.path().join("checkout");
        let store = temp.path().join("store");
        fs::create_dir_all(checkout.join("src"))?;
        fs::write(checkout.join("src/lib.rs"), "one")?;
        let edits: [&dyn Fn() -> io::Result<()>; 3] = [
            &|| fs::write(checkout.join("src/lib.rs"), "two"),
            &|| fs::write(checkout.join("src/late.rs"), "new"),
            &|| fs::remove_file(checkout.join("src/late.rs")),
        ];
        for edit in edits {
            let files = inspect(&checkout, false)?;
            edit()?;
            assert!(save(&checkout, &checkout, &files, &store).is_err());
            assert_eq!(fs::read_dir(&store)?.count(), 0);
        }
        save(&checkout, &checkout, &inspect(&checkout, false)?, &store)?;
        assert_eq!(fs::read_dir(&store)?.count(), 1);
        Ok(())
    }

    #[test]
    fn archive_keeps_modes_link_targets_and_long_paths() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let checkout = temp.path().join("checkout");
        let deep = checkout.join("d".repeat(120)).join("e".repeat(120));
        let sealed = checkout.join("sealed");
        fs::create_dir_all(&deep)?;
        fs::create_dir(&sealed)?;
        fs::write(deep.join("file"), "deep")?;
        fs::write(sealed.join("run"), "script")?;
        fs::set_permissions(sealed.join("run"), fs::Permissions::from_mode(0o540))?;
        symlink("./sealed/../sealed/run", checkout.join("short"))?;
        symlink("x".repeat(300), checkout.join("long"))?;
        // Caches and other checkouts follow their own rules.
        fs::create_dir_all(checkout.join("node_modules/dep"))?;
        fs::create_dir_all(checkout.join("other/.git"))?;
        fs::set_permissions(&sealed, fs::Permissions::from_mode(0o550))?;
        let files = inspect(&checkout, false)?;
        assert_eq!(
            files.skipped().collect::<Vec<_>>(),
            [Path::new("node_modules"), Path::new("other")]
        );
        let store = temp.path().join("store");
        let (file, sha256) = save(&checkout, &checkout, &files, &store)?;
        assert_eq!(fs::read_dir(&store)?.count(), 1, "temporary copy survived");
        let restored = temp.path().join("restored");
        extract(&file, &restored, &sha256)?;
        assert!(files.same_contents(&inspect(&restored, false)?));
        assert_eq!(
            fs::read_link(restored.join("short"))?,
            Path::new("./sealed/../sealed/run")
        );
        for root in [&checkout, &restored] {
            fs::set_permissions(root.join("sealed"), fs::Permissions::from_mode(0o700))?;
        }
        Ok(())
    }
}
