//! Every record from one salvage::apply shares a workspace and save time.
use super::{Place, Saved, relative, salvage};
use crate::util;
use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    os::unix::fs::DirBuilderExt,
    path::{Component, Path, PathBuf},
};

pub(super) struct Recovery<'a> {
    pub workspace: &'a Path,
    pub at: u64,
    pub id: String,
    pub places: Vec<&'a Place>,
}

pub(super) fn groups(saved: &[Saved]) -> Vec<Recovery<'_>> {
    let mut groups = BTreeMap::new();
    for entry in saved {
        let key = (entry.at, entry.nanos, entry.workspace.as_path());
        groups
            .entry(key)
            .or_insert_with(|| {
                let mut hash = Sha256::new();
                hash.update(entry.at.to_be_bytes());
                hash.update(entry.nanos.to_be_bytes());
                hash.update(entry.workspace.as_os_str().as_encoded_bytes());
                Recovery {
                    workspace: &entry.workspace,
                    at: entry.at,
                    id: format!("{:x}", hash.finalize())[..12].to_owned(),
                    places: Vec::new(),
                }
            })
            .places
            .push(&entry.place);
    }
    groups.into_values().rev().collect()
}

pub(super) fn run(home: &Path, saved: &[Saved], name: &str, into: Option<PathBuf>) -> Result<()> {
    let groups = groups(saved);
    let matches: Vec<_> = groups
        .iter()
        .filter(|group| {
            group.id == name
                || group.workspace.file_name().is_some_and(|leaf| leaf == name)
                || relative(group.workspace, home) == name
                || group.workspace == Path::new(name)
                || group
                    .places
                    .iter()
                    .any(|place| matches!(place, Place::Branch {branch, ..} if branch == name))
        })
        .collect();
    let group = match matches.as_slice() {
        [group] => group,
        [] => bail!("no saved work named {name:?}; see `sweep wip`"),
        _ => bail!(
            "ambiguous recovery {name:?}; use an ID from `sweep wip`: {}",
            matches
                .iter()
                .map(|g| g.id.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    };
    let leaf = group
        .workspace
        .file_name()
        .context("missing workspace name")?;
    let dest =
        into.unwrap_or_else(|| PathBuf::from(format!("{}-restored", leaf.to_string_lossy())));
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&dest)
        .with_context(|| format!("create new directory {}", dest.display()))?;
    let dest = dest.canonicalize()?;
    println!(
        "Restoring {} into {}",
        group.workspace.display(),
        dest.display()
    );
    // Keep successful worktrees registered, even if a later recovery fails.
    let mut number = 0;
    for place in &group.places {
        if let Place::Scratch { file, count } = place {
            salvage::scratch::extract(file, &dest, *count)
                .with_context(|| format!("restore {}", file.display()))?;
            println!("Restored {count} scratch files");
            continue;
        }
        number += 1;
        let root = if number == 1 {
            dest.clone()
        } else {
            let dir = dest.join(format!("repo-{number}"));
            fs::create_dir(&dir)?;
            dir
        };
        if let Place::Orphan {
            file,
            checkout,
            sha256,
        } = place
        {
            let files = root.join("files");
            salvage::orphan::extract(file, &files, sha256)
                .with_context(|| format!("restore {}", file.display()))?;
            println!(
                "Restored the files of {} at {}. Its Git registration was gone before cleanup, so there is no history",
                checkout.display(),
                files.display()
            );
            continue;
        }
        restore_git(place, &root)
            .with_context(|| format!("restore Git work in {}", root.display()))?;
    }
    Ok(())
}

fn restore_git(place: &Place, root: &Path) -> Result<()> {
    let repo = root.join("restored.git");
    match place {
        Place::Branch {
            repo,
            branch,
            commit,
        } => {
            let reference = format!("refs/heads/{branch}");
            let tip = salvage::git(repo, &["--git-dir=.", "rev-parse", "--verify", &reference])?;
            ensure!(&tip == commit, "{branch} changed since cleanup");
            return checkout(repo, root, 0, commit, branch);
        }
        Place::Bundle {
            file,
            links,
            stash,
            base,
        } => {
            match base {
                Some(base) => salvage::restore_based(file, base, links, &repo)?,
                None => salvage::clone_bundle(file, &repo)?,
            }
            links.restore(&repo, stash)?;
        }
        Place::ShallowArchive { file } | Place::PartialArchive { file } => {
            let mut archive = tar::Archive::new(fs::File::open(file)?);
            archive.set_overwrite(false);
            for entry in archive.entries()? {
                let mut entry = entry?;
                let path = entry.path()?;
                let kind = entry.header().entry_type();
                ensure!(
                    path.starts_with("restored.git")
                        && path.components().all(|c| matches!(c, Component::Normal(_)))
                        && (kind.is_dir() || kind.is_file()),
                    "unexpected repository archive entry {}",
                    path.display()
                );
                ensure!(entry.unpack_in(root)?, "unsafe repository archive path");
            }
        }
        Place::Scratch { .. } | Place::Orphan { .. } => unreachable!(),
    }
    let refs = salvage::verified_refs(&repo)?;
    println!("Restored repository {}", repo.display());
    if matches!(place, Place::PartialArchive { .. }) {
        println!(
            "Partial history: set remote.origin.url in {} to fetch absent blobs.",
            repo.display()
        );
    }
    let mut branches = refs.wip().peekable();
    if branches.peek().is_none() {
        if !refs.has_head() {
            println!(
                "No HEAD commit. The recovered refs are in {}.",
                repo.display()
            );
            return Ok(());
        }
        if matches!(place, Place::PartialArchive { .. }) && !salvage::tree_available(&repo, "HEAD")?
        {
            println!(
                "HEAD needs blobs the original clone never downloaded. Restored refs only in {}.",
                repo.display()
            );
            return Ok(());
        }
        checkout(&repo, root, 0, "HEAD", "HEAD")?;
    } else {
        for (index, (branch, oid)) in branches.enumerate() {
            checkout(&repo, root, index, oid, &String::from_utf8_lossy(branch))?;
        }
    }
    Ok(())
}

fn checkout(repo: &Path, root: &Path, index: usize, revision: &str, label: &str) -> Result<()> {
    let path = root.join(if index == 0 {
        "worktree".into()
    } else {
        format!("worktree-{}", index + 1)
    });
    util::command_output(
        salvage::command(repo)
            .args([
                "--git-dir=.",
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "filter.lfs.process=",
                "-c",
                "filter.lfs.smudge=",
                "-c",
                "filter.lfs.required=false",
                "worktree",
                "add",
                "--detach",
                "--",
            ])
            .arg(&path)
            .arg(revision),
    )?;
    println!("Restored {label} at {}", path.display());
    Ok(())
}
