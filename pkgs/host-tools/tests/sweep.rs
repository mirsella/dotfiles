use anyhow::{ensure, Context, Result};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs,
    os::unix::fs::{symlink, PermissionsExt},
    path::Path,
    process::Command,
    time::{Duration, SystemTime},
};

/// Point every per-user location sweep reads at the test home, so no test
/// reaches the real Trash, caches or package stores. The mount table holds
/// only the test home, so no mounted drive's Trash is in reach either. The
/// session bus is out of reach too, so no test notifies the desktop.
trait Isolated {
    fn isolated(&mut self, home: &std::path::Path) -> &mut Self;
}

impl Isolated for Command {
    fn isolated(&mut self, home: &std::path::Path) -> &mut Self {
        let table = home.join(".mountinfo");
        fs::write(
            &table,
            format!("1 0 0:1 / {} rw - btrfs /dev/test rw\n", home.display()),
        )
        .expect("write the test mount table");
        self.env("HOME", home)
            .env("SWEEP_MOUNTINFO", table)
            .env("SWEEP_NIX_ROOTS", home.join(".nix-roots"))
            .env_remove("SWEEP_ONLY")
            .env_remove("NPM_CONFIG_CACHE")
            .env_remove("NPM_CONFIG_USERCONFIG")
            .env_remove("npm_config_userconfig")
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env("XDG_CACHE_HOME", home.join(".cache"))
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_STATE_HOME", home.join(".local/state"))
            .env("XDG_RUNTIME_DIR", home.join(".run"))
            .env(
                "DBUS_SESSION_BUS_ADDRESS",
                format!("unix:path={}", home.join(".run/bus").display()),
            )
            .env_remove("npm_config_cache")
            .env_remove("PNPM_HOME")
    }
}

fn age(path: &Path, old: SystemTime) -> Result<()> {
    if path.is_dir() {
        for entry in fs::read_dir(path)? {
            age(&entry?.path(), old)?;
        }
    }
    fs::File::open(path)?.set_modified(old)?;
    Ok(())
}

#[test]
fn keeps_files_and_directories_in_place_until_released() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let home = temp.path().canonicalize()?;
    let workspace = home.join("dev/scratch/job");
    let sibling = home.join("dev/scratch/job-other");
    let output = workspace.join("output");
    let file = output.join("report.txt");
    fs::create_dir_all(&output)?;
    fs::create_dir(&sibling)?;
    fs::write(&file, "result\n")?;
    let old = SystemTime::now() - Duration::from_secs(8 * 86_400);
    for path in [&file, &output, &workspace, &sibling] {
        fs::File::open(path)?.set_modified(old)?;
    }

    let sweep = |cwd: &Path, args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_host-tools"))
            .arg("sweep")
            .args(args)
            .current_dir(cwd)
            .isolated(&home)
            .env("STATE_DIRECTORY", home.join("state"))
            .output()
    };
    let run = |cwd: &Path, args: &[&str]| -> Result<String> {
        let result = sweep(cwd, args)?;
        ensure!(
            result.status.success(),
            "{args:?}: {}{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        Ok(String::from_utf8(result.stdout)?)
    };

    let rejected = sweep(&home, &["keep", "dev"])?;
    assert!(!rejected.status.success());
    assert!(
        String::from_utf8_lossy(&rejected.stderr).contains("not in a workspace managed by sweep")
    );
    let held = run(&workspace, &["keep", "output/report.txt", "--for", "2d"])?;
    assert!(held.contains("Holding workspace dev/scratch/job."));

    let rows: Vec<Value> = serde_json::from_str(&run(&home, &["--json"])?)?;
    let row = rows
        .iter()
        .find(|row| row["path"] == "dev/scratch/job")
        .unwrap();
    assert_eq!(row["state"], "waiting");
    assert!(row["reason"]
        .as_str()
        .unwrap()
        .contains("dev/scratch/job/output/report.txt until"));

    run(&home, &["auto"])?;
    assert_eq!(fs::read_to_string(&file)?, "result\n");
    assert!(!sibling.exists(), "the hold must not match a path prefix");

    let link = workspace.join("link");
    symlink(home.join("missing-target"), &link)?;
    run(&home, &["keep", "dev/scratch/job/link"])?;
    assert!(run(&home, &["keep"])?.contains("dev/scratch/job/link"));
    fs::remove_file(&link)?;
    run(&home, &["unkeep", "dev/scratch/job/link"])?;
    run(&home, &["keep", "dev/scratch/job/output"])?;
    fs::remove_file(&file)?;
    run(&workspace, &["unkeep", "output/report.txt"])?;
    for path in [&output, &workspace] {
        fs::File::open(path)?.set_modified(old)?;
    }
    run(&home, &["clean", "--yes"])?;
    assert!(output.is_dir(), "the directory hold must still apply");

    run(&home, &["unkeep", "dev/scratch/job/output"])?;
    run(&home, &["clean", "--yes"])?;
    assert!(
        !workspace.exists(),
        "the released workspace should be removed"
    );
    Ok(())
}

#[test]
fn ownerless_scratch_waits_three_days_and_reports_eligibility() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let home = temp.path().canonicalize()?;
    let workspace = home.join("dev/scratch/job");
    fs::create_dir_all(&workspace)?;
    let age = |days: u64| {
        fs::File::open(&workspace)?
            .set_modified(SystemTime::now() - Duration::from_secs(days * 86_400))
    };
    let run = |args: &[&str]| -> Result<Vec<u8>> {
        let output = Command::new(env!("CARGO_BIN_EXE_host-tools"))
            .arg("sweep")
            .args(args)
            .current_dir(&home)
            .isolated(&home)
            .env("STATE_DIRECTORY", home.join("state"))
            .output()?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(output.stdout)
    };

    age(2)?;
    let rows: Vec<Value> = serde_json::from_slice(&run(&["--json"])?)?;
    let [row] = rows.as_slice() else {
        panic!("expected one workspace, got {rows:?}");
    };
    assert_eq!(row["state"], "later");
    let eligible = chrono::DateTime::parse_from_rfc3339(row["eligible_at"].as_str().unwrap())?;
    let in_a_day = chrono::Local::now() + chrono::Duration::days(1);
    assert!(
        (eligible.timestamp() - in_a_day.timestamp()).abs() < 60,
        "{eligible}"
    );
    run(&["auto"])?;
    assert!(workspace.is_dir());
    age(4)?;
    let database = home.join(".local/share/opencode/opencode.db");
    fs::create_dir_all(database.parent().unwrap())?;
    symlink(home.join("missing.db"), &database)?;
    let rows: Vec<Value> = serde_json::from_slice(&run(&["status", "--json"])?)?;
    assert_ne!(rows[0]["state"], "due");
    assert!(rows[0]["reason"].as_str().unwrap().contains("OpenCode"));
    fs::remove_file(database)?;
    run(&["auto"])?;
    assert!(!workspace.exists());
    Ok(())
}

#[test]
fn forecast_cleanup_brings_forward_only_the_selected_window() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let home = temp.path().canonicalize()?;
    let scratch = home.join("dev/scratch");
    let already_due = scratch.join("already-due");
    let within = scratch.join("within-window");
    let outside = scratch.join("outside-window");
    let held = scratch.join("held");
    let now = SystemTime::now();
    for (path, hours) in [
        (&already_due, 8 * 24),
        (&within, 2 * 24 + 2),
        (&outside, 2 * 24 - 2),
        (&held, 2 * 24 + 2),
    ] {
        fs::create_dir_all(path)?;
        age(path, now - Duration::from_secs(hours * 3_600))?;
    }

    let sweep = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_host-tools"))
            .arg("sweep")
            .args(args)
            .current_dir(&home)
            .isolated(&home)
            .env("STATE_DIRECTORY", home.join("state"))
            .env("XDG_DATA_HOME", home.join("data"))
            .output()
    };
    let run = |args: &[&str]| -> Result<String> {
        let output = sweep(args)?;
        ensure!(output.status.success(), "{args:?}: {output:?}");
        Ok(String::from_utf8(output.stdout)?)
    };

    run(&["keep", "dev/scratch/held"])?;
    let status = run(&["status"])?;
    assert!(status.contains("Within a day: 2 ("), "{status}");
    assert!(status.contains("3 days: 3 ("), "{status}");

    let preview = run(&["clean", "--within", "1d", "--dry-run"])?;
    assert!(preview.contains("Remove 2 workspaces ("));
    assert!(preview.contains("dev/scratch/already-due"));
    assert!(preview.contains("dev/scratch/within-window"));
    assert!(!preview.contains("dev/scratch/outside-window"));
    assert!(!preview.contains("dev/scratch/held"));
    assert!(within.is_dir());
    assert!(!sweep(&[
        "clean",
        "--only",
        "workspaces",
        "--older-than",
        "1h",
        "--within",
        "3d",
        "--dry-run"
    ])?
    .status
    .success());

    run(&["clean", "--within", "1d", "--yes"])?;
    assert!(!already_due.exists());
    assert!(!within.exists());
    assert!(outside.is_dir());
    assert!(held.is_dir());
    Ok(())
}

fn recovery_command(home: &Path, args: &[&str], success: bool) -> Result<String> {
    let output = Command::new(env!("CARGO_BIN_EXE_host-tools"))
        .arg("sweep")
        .args(args)
        .current_dir(home)
        .isolated(home)
        .env("STATE_DIRECTORY", home.join("state"))
        .env("GIT_CEILING_DIRECTORIES", home)
        .env_remove("GIT_NO_LAZY_FETCH")
        .output()?;
    ensure!(output.status.success() == success, "{args:?}: {output:?}");
    Ok(String::from_utf8([output.stdout, output.stderr].concat())?)
}

fn git(cwd: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .args([
            "-c",
            "user.name=sweep",
            "-c",
            "user.email=sweep@example.invalid",
            "-c",
            "maintenance.auto=false",
        ])
        .args(args)
        .current_dir(cwd)
        .env_remove("GIT_NO_LAZY_FETCH")
        .output()?;
    ensure!(output.status.success(), "{args:?}: {output:?}");
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

#[test]
fn only_auto_repairs_idle_packed_refs_and_saves_linked_edits() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let home = temp.path().canonicalize()?;
    let workspace = home.join("dev/scratch/probe");
    let source = workspace.join("source");
    let linked = workspace.join("linked");
    fs::create_dir_all(&source)?;
    git(&source, &["init", "-q", "--ref-format=files"])?;
    git(&source, &["commit", "-qm", "init", "--allow-empty"])?;
    git(
        &source,
        &["worktree", "add", "-b", "topic", linked.to_str().unwrap()],
    )?;
    fs::write(linked.join("note"), "local change")?;
    let notes = workspace.join("notes.md");
    fs::write(&notes, "original")?;
    git(&source, &["pack-refs", "--all"])?;
    let refs = source.join(".git/refs");
    fs::remove_dir_all(&refs)?;
    let sweep = |args: &[&str]| recovery_command(&home, args, true);
    sweep(&["auto", "--only", "workspaces"])?;
    assert!(!refs.exists());
    let old = SystemTime::now() - Duration::from_secs(8 * 86400);
    for path in [&notes, &linked.join("note")] {
        age(&workspace, old)?;
        fs::write(path, "local change")?;
        let log = sweep(&["auto", "--only", "workspaces"])?;
        assert!(!refs.exists() && workspace.exists(), "{log}");
    }
    let locked = source.join(".git/worktrees/linked/locked");
    fs::write(&locked, "paused")?;
    age(&workspace, old)?;
    let log = sweep(&["auto", "--only", "workspaces"])?;
    assert!(log.contains("is locked") && !refs.exists(), "{log}");
    fs::remove_file(locked)?;
    age(&workspace, old)?;
    let preview = sweep(&["clean", "--dry-run", "--only", "workspaces"])?;
    assert!(
        preview.contains("/linked") && preview.contains("/source"),
        "{preview}"
    );
    assert!(!refs.exists());
    let log = sweep(&["auto", "--only", "workspaces"])?;
    assert!(
        log.contains("Restored missing") && !workspace.exists(),
        "{log}"
    );
    // A configured smudge process could contact a server. Restoration must
    // bypass it even when the user's Git config marks it required.
    fs::create_dir_all(home.join(".config/git"))?;
    fs::write(home.join(".config/git/attributes"), "note filter=lfs\n")?;
    fs::write(
        home.join(".gitconfig"),
        "[filter \"lfs\"]\nprocess = false\nrequired = true\n",
    )?;
    sweep(&["restore", "probe"])?;
    assert_eq!(
        fs::read_to_string(home.join("probe-restored/worktree/note"))?,
        "local change"
    );
    let restored = home.join("probe-restored/restored.git");
    assert!(git(&restored, &["remote"])?.is_empty());
    let branch = git(
        &restored,
        &[
            "for-each-ref",
            "--format=%(refname)",
            "refs/heads/sweep/wip/",
        ],
    )?;
    assert_eq!(
        git(&restored, &["show", &format!("{branch}:note")])?,
        "local change"
    );
    Ok(())
}

#[test]
fn scratch_recovery_keeps_oversize_work_and_requires_an_unambiguous_destination() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let home = temp.path().canonicalize()?;
    let old = SystemTime::now() - Duration::from_secs(8 * 86400);
    let dump = "output\n".repeat(700_000);
    for path in ["dev/scratch/job", "dev/scratch/large"] {
        let folder = home.join(path);
        fs::create_dir_all(&folder)?;
        fs::write(folder.join("notes.md"), path)?;
        if path.ends_with("large") {
            fs::File::create(folder.join("repro.c"))?.set_len(100 << 20)?;
        } else {
            fs::write(folder.join("strings.txt"), &dump)?;
        }
        age(&folder, old)?;
    }
    let sweep = |args: &[&str], success| recovery_command(&home, args, success);
    let log = sweep(&["clean", "--only", "workspaces", "--yes"], true)?;
    assert!(
        log.contains("100 MiB recovery limit; largest: repro.c"),
        "{log}"
    );
    assert!(home.join("dev/scratch/large/repro.c").exists());
    let job = home.join("dev/scratch/job");
    assert!(!job.exists(), "{log}");
    fs::create_dir(&job)?;
    fs::write(job.join("notes.md"), "second run")?;
    age(&job, old)?;
    sweep(&["clean", "--only", "workspaces", "--yes"], true)?;
    let listing = sweep(&["wip"], true)?;
    let ids = listing
        .lines()
        .filter_map(|line| line.trim().strip_prefix("sweep restore "))
        .collect::<Vec<_>>();
    let [new, old] = ids.as_slice() else {
        panic!("{listing}")
    };
    let ambiguous = sweep(&["restore", "job"], false)?;
    assert!(ambiguous.contains("ambiguous recovery"), "{ambiguous}");
    assert!(!home.join("job-restored").exists());
    sweep(&["restore", new], true)?;
    sweep(&["restore", old], false)?;
    assert_eq!(
        fs::read_to_string(home.join("job-restored/notes.md"))?,
        "second run"
    );
    sweep(&["restore", old, "--into", "other"], true)?;
    assert!(fs::read_to_string(home.join("other/strings.txt"))? == dump);
    assert_eq!(
        fs::read_to_string(home.join("other/notes.md"))?,
        "dev/scratch/job"
    );
    let index = home.join("state/saved.json");
    let mut entries: Value = serde_json::from_slice(&fs::read(&index)?)?;
    entries[0]["at"] = 0.into();
    fs::write(index, serde_json::to_vec(&entries)?)?;
    sweep(&["restore", "job", "--into", "latest"], true)?;
    assert_eq!(
        fs::read_to_string(home.join("latest/notes.md"))?,
        "second run"
    );
    Ok(())
}

#[test]
fn committed_lfs_payload_in_linked_worktree_storage_blocks_removal() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let home = temp.path().canonicalize()?;
    let root = home.join("dev/scratch/lfs");
    let repo = root.join("source");
    let linked = root.join("linked");
    let storage = root.join("private-lfs");
    fs::create_dir_all(&repo)?;
    git(&repo, &["init", "--quiet"])?;
    git(&repo, &["commit", "--allow-empty", "-qm", "root"])?;
    git(&repo, &["config", "extensions.worktreeConfig", "true"])?;
    git(
        &repo,
        &["worktree", "add", "-b", "local", linked.to_str().unwrap()],
    )?;
    git(
        &linked,
        &[
            "config",
            "--worktree",
            "lfs.storage",
            storage.to_str().unwrap(),
        ],
    )?;
    let oid = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";
    let payload = storage.join("objects/2c/f2").join(oid);
    fs::create_dir_all(payload.parent().unwrap())?;
    fs::write(&payload, "hello")?;
    fs::write(
        linked.join("asset"),
        format!("version https://git-lfs.github.com/spec/v1\noid sha256:{oid}\nsize 5\n"),
    )?;
    git(&linked, &["add", "asset"])?;
    git(&linked, &["commit", "-qm", "unpublished asset"])?;
    age(&root, SystemTime::now() - Duration::from_secs(8 * 86400))?;
    let log = recovery_command(&home, &["auto", "--only", "workspaces"], true)?;
    assert!(log.contains("custom lfs.storage"), "{log}");
    assert_eq!(fs::read_to_string(payload)?, "hello");
    Ok(())
}

#[test]
fn partial_recovery_saves_promised_blob_clones_but_blocks_missing_trees() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let home = temp.path().canonicalize()?;
    let upstream = home.join("upstream");
    let workspace = home.join("dev/scratch/partial");
    let checkout = workspace.join("checkout");
    let removable = home.join("dev/scratch/removable");
    fs::create_dir_all(&upstream)?;
    fs::create_dir_all(&workspace)?;
    fs::create_dir(&removable)?;
    git(&upstream, &["init", "--quiet"])?;
    git(&upstream, &["config", "uploadpack.allowFilter", "true"])?;
    fs::write(upstream.join("file"), "historical blob\n")?;
    git(&upstream, &["add", "file"])?;
    git(&upstream, &["commit", "-qm", "initial"])?;
    let historical = git(&upstream, &["rev-parse", "HEAD:file"])?;
    fs::write(upstream.join("file"), "current blob\n")?;
    git(&upstream, &["commit", "-qam", "tip"])?;
    git(
        &workspace,
        &[
            "clone",
            "--quiet",
            "--filter=tree:0",
            &format!("file://{}", upstream.display()),
            "checkout",
        ],
    )?;
    fs::write(checkout.join("file"), "local edit\n")?;
    let recoverable = removable.join("blobless");
    git(
        &removable,
        &[
            "clone",
            "--quiet",
            "--filter=blob:none",
            &format!("file://{}", upstream.display()),
            "blobless",
        ],
    )?;
    let linked = removable.join("linked");
    fs::write(removable.join("issue.md"), "pause on HTTP/2\n")?;
    fs::write(removable.join("repro.c"), "int main() {}\n")?;
    fs::write(removable.join("build.log"), "generated")?;
    fs::write(removable.join(".private.md"), "hidden")?;
    symlink("issue.md", removable.join("linked.md"))?;
    git(
        &recoverable,
        &["worktree", "add", "--detach", linked.to_str().unwrap()],
    )?;
    fs::write(linked.join("file"), "staged edit\n")?;
    git(&linked, &["add", "file"])?;
    // A bare partial clone has refs but never checked out even the tip's blobs.
    git(
        &removable,
        &[
            "clone",
            "--bare",
            "--filter=blob:none",
            &format!("file://{}", upstream.display()),
            "unmaterialized.git",
        ],
    )?;
    fs::rename(&upstream, home.join("offline"))?;
    let now = SystemTime::now();
    let old = now - Duration::from_secs(5 * 86_400);
    age(&workspace, old)?;
    age(&removable, now - Duration::from_secs(8 * 86_400))?;
    let run = |args: &[&str]| recovery_command(&home, args, true);

    let preview = || run(&["clean", "--only", "workspaces", "--dry-run"]);
    git(&recoverable, &["branch", "sweep/wip/incomplete", "HEAD~1"])?;
    age(&removable, old)?;
    let log = preview()?;
    assert!(log.contains("needs a missing blob"), "{log}");
    git(&recoverable, &["branch", "-D", "sweep/wip/incomplete"])?;
    let attributes = linked.join(".gitattributes");
    fs::write(&attributes, "file filter=lfs\n")?;
    age(&removable, old)?;
    let log = preview()?;
    assert!(log.contains("Git LFS changes"), "{log}");
    fs::remove_file(attributes)?;
    let objects = recoverable.join(".git/lfs/objects");
    fs::create_dir_all(&objects)?;
    fs::write(objects.join("payload"), "unpublished")?;
    age(&removable, old)?;
    let log = preview()?;
    assert!(log.contains("local Git LFS objects"), "{log}");
    fs::remove_file(objects.join("payload"))?;
    age(&removable, old)?;
    assert!(git(&recoverable, &["branch", "--list", "sweep/wip/*"])?.is_empty());
    assert!(run(&["wip"])?.contains("No saved work"));

    for args in [
        &[
            "clean",
            "--only",
            "workspaces",
            "--older-than",
            "6hr",
            "--dry-run",
        ][..],
        &["clean", "--within", "3d", "--dry-run"],
    ] {
        let preview = run(args)?;
        assert!(
            preview.contains("partial clone has a missing tree"),
            "{preview}"
        );
        assert!(preview.contains("dev/scratch/removable"));
        assert!(preview.contains("2 scratch files"), "{preview}");
        assert!(preview.contains("Remove 1 workspace ("));
    }
    assert!(removable.is_dir());
    run(&[
        "clean",
        "--only",
        "workspaces",
        "--older-than",
        "6hr",
        "--yes",
    ])?;
    assert!(!removable.exists());
    assert_eq!(fs::read_to_string(checkout.join("file"))?, "local edit\n");
    assert!(git(&checkout, &["branch", "--list", "sweep/wip/*"])?.is_empty());
    let wip = run(&["wip"])?;
    assert!(wip.contains("Partial history"), "{wip}");
    assert_eq!(wip.matches("sweep restore ").count(), 1);
    let id = wip
        .split_once("sweep restore ")
        .unwrap()
        .1
        .lines()
        .next()
        .unwrap();
    let restored_log = run(&["restore", id, "--into", "recovered"])?;
    assert!(
        restored_log.contains("Restored refs only"),
        "{restored_log}"
    );
    let root = home.join("recovered");
    assert_eq!(
        git(&root.join("repo-2/restored.git"), &["rev-parse", "HEAD"])?,
        git(&home.join("offline"), &["rev-parse", "HEAD"])?
    );
    assert!(!root.join("repo-2/worktree").exists());
    assert_eq!(
        fs::read_to_string(root.join("issue.md"))?,
        "pause on HTTP/2\n"
    );
    assert_eq!(fs::read_to_string(root.join("repro.c"))?, "int main() {}\n");
    assert_eq!(
        fs::read_to_string(root.join("worktree/file"))?,
        "staged edit\n"
    );
    for path in ["build.log", ".private.md", "linked.md"] {
        assert!(!root.join(path).exists());
    }
    assert!(run(&["wip"])?.contains(id));
    let restored = root.join("restored.git");
    let branch = git(
        &restored,
        &[
            "for-each-ref",
            "--format=%(refname)",
            "refs/heads/sweep/wip/",
        ],
    )?;
    assert_eq!(
        git(&restored, &["show", &format!("{branch}:file")])?,
        "staged edit"
    );
    assert_eq!(git(&restored, &["show", "HEAD:file"])?, "current blob");
    let objects = git(
        &restored,
        &[
            "rev-list",
            "--objects",
            "--all",
            "--missing=print",
            "--no-object-names",
        ],
    )?;
    assert!(objects.lines().any(|line| line == format!("?{historical}")));

    let recent = now - Duration::from_secs(86_400);
    fs::File::open(checkout.join("file"))?.set_modified(recent)?;
    let forecast = run(&["clean", "--within", "1d", "--dry-run"])?;
    assert!(
        !forecast.contains("partial clone has a missing tree"),
        "{forecast}"
    );
    assert!(
        forecast.contains("Nothing in that forecast can go."),
        "{forecast}"
    );

    fs::rename(home.join("offline"), &upstream)?;
    git(
        &restored,
        &[
            "config",
            "remote.origin.url",
            &format!("file://{}", upstream.display()),
        ],
    )?;
    assert_eq!(git(&restored, &["show", "HEAD~1:file"])?, "historical blob");
    let tree = git(&upstream, &["rev-parse", "HEAD~1^{tree}"])?;
    git(
        &checkout,
        &[
            "fetch",
            "--no-write-fetch-head",
            "origin",
            &tree,
            &historical,
        ],
    )?;
    age(&workspace, old)?;
    fs::File::open(checkout.join("file"))?.set_modified(recent)?;
    let forecast = run(&["clean", "--within", "1d", "--dry-run"])?;
    assert!(
        forecast.contains("Nothing in that forecast can go."),
        "{forecast}"
    );
    let cleaned = run(&[
        "clean",
        "--only",
        "workspaces",
        "--older-than",
        "6hr",
        "--yes",
    ])?;
    assert!(cleaned.contains("Saved "));
    assert!(!workspace.exists());
    Ok(())
}

#[test]
fn empty_git_markers_go_only_with_a_cache() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let home = temp.path().canonicalize()?;
    let root = home.join("dev/scratch");
    for (path, contents) in [
        ("cached/uv/sdists-v9/.git", ""),
        ("invalid/uv/sdists-v9/.git", "not a gitfile"),
        ("plain/notes/.git", ""),
    ] {
        let file = root.join(path);
        fs::create_dir_all(file.parent().unwrap())?;
        fs::write(&file, contents)?;
    }
    for name in ["cached", "invalid"] {
        fs::write(
            root.join(name).join("uv/CACHEDIR.TAG"),
            "Signature: 8a477f597d28d172789f06886806bc55",
        )?;
    }
    age(&root, SystemTime::now() - Duration::from_secs(8 * 86_400))?;
    let log = recovery_command(&home, &["auto", "--only", "workspaces"], true)?;
    assert!(!root.join("cached").exists(), "{log}");
    for kept in ["invalid/uv/sdists-v9", "plain/notes"] {
        let path = root.join(kept);
        assert!(path.join(".git").exists(), "{log}");
        assert!(
            log.contains(&format!("cannot inspect nested {}", path.display())),
            "{log}"
        );
    }
    Ok(())
}

/// A linked worktree of `project` at `checkout`, with its registration gone.
fn orphan(project: &Path, checkout: &Path) -> Result<()> {
    if !project.exists() {
        fs::create_dir_all(project)?;
        git(project, &["init", "--quiet"])?;
        fs::write(project.join("note"), "original\n")?;
        git(project, &["add", "."])?;
        git(project, &["commit", "-qm", "initial"])?;
    }
    fs::create_dir_all(checkout.parent().unwrap())?;
    let path = checkout.to_str().unwrap();
    git(project, &["worktree", "add", "-q", "--detach", path])?;
    fs::write(checkout.join("note"), "only copy\n")?;
    let pointer = fs::read_to_string(checkout.join(".git"))?;
    fs::remove_dir_all(pointer.trim().strip_prefix("gitdir: ").unwrap())?;
    Ok(())
}

#[test]
fn checkout_without_its_registration_is_saved_as_files() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let home = temp.path().canonicalize()?;
    let old = SystemTime::now() - Duration::from_secs(8 * 86_400);
    let project = home.join("src/project");
    let job = home.join("dev/scratch/job");
    let lost = job.join("lost");
    orphan(&project, &lost)?;
    age(&job, old)?;
    // An edit in place changes no directory time.
    fs::write(lost.join("note"), "newer copy\n")?;
    let auto = || recovery_command(&home, &["auto", "--only", "workspaces"], true);
    let log = auto()?;
    assert!(lost.exists(), "{log}");
    age(&job, old)?;
    let preview = recovery_command(&home, &["clean", "--dry-run"], true)?;
    assert!(
        preview.contains("the files of 1 checkout without Git metadata") && lost.exists(),
        "{preview}"
    );
    let log = auto()?;
    assert!(!job.exists(), "{log}");
    assert!(log.contains("could not check its history"), "{log}");
    let listing = recovery_command(&home, &["wip"], true)?;
    assert!(listing.contains("without Git history"), "{listing}");
    let log = recovery_command(&home, &["restore", "job"], true)?;
    assert!(log.contains("there is no history"), "{log}");
    let files = home.join("job-restored/files");
    assert_eq!(fs::read_to_string(files.join("note"))?, "newer copy\n");
    assert!(!files.join(".git").exists());

    // A damaged archive must not restore as if it were intact.
    let index = home.join("state/saved.json");
    let mut entries: Value = serde_json::from_slice(&fs::read(&index)?)?;
    let archive = Path::new(entries[0]["place"]["file"].as_str().unwrap()).to_owned();
    let mut bytes = fs::read(&archive)?;
    bytes[600] ^= 1;
    fs::write(&archive, bytes)?;
    let log = recovery_command(&home, &["restore", "job", "--into", "damaged"], false)?;
    assert!(log.contains("checksum changed"), "{log}");
    assert!(!home.join("damaged/files").exists());
    entries[0]["at"] = 0.into();
    fs::write(index, serde_json::to_vec(&entries)?)?;
    recovery_command(&home, &["wip"], true)?;
    assert!(!archive.exists(), "the archive outlived its retention");
    Ok(())
}

#[test]
fn disposable_scratch_still_saves_a_checkout_without_its_registration() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let home = temp.path().canonicalize()?;
    let old = SystemTime::now() - Duration::from_secs(8 * 86_400);
    let project = home.join("dev/project");
    let parent = home.join("dev/parent");
    git(&home, &["init", "-q", project.to_str().unwrap()])?;
    git(&project, &["commit", "-qm", "initial", "--allow-empty"])?;
    git(
        &project,
        &["worktree", "add", "-qb", "parent", parent.to_str().unwrap()],
    )?;
    orphan(
        &home.join("src/dependency"),
        &parent.join(".scratch/lab/lost"),
    )?;
    age(&parent, old)?;
    age(&project.join(".git/worktrees"), old)?;
    let log = recovery_command(&home, &["auto", "--only", "workspaces"], true)?;
    assert!(!parent.exists(), "{log}");
    recovery_command(&home, &["restore", "parent"], true)?;
    assert_eq!(
        fs::read_to_string(home.join("parent-restored/files/note"))?,
        "only copy\n"
    );
    Ok(())
}

#[test]
fn checkout_without_its_registration_stays_when_its_files_are_not_enough() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let home = temp.path().canonicalize()?;
    let root = home.join("dev/scratch");
    let unreadable = home.join("src/unreadable");
    orphan(&home.join("src/gone"), &root.join("gone/lost"))?;
    fs::remove_dir_all(home.join("src/gone"))?;
    orphan(&unreadable, &root.join("unreadable/lost"))?;
    orphan(&root.join("inside/project"), &root.join("inside/lost"))?;
    orphan(&home.join("src/renamed"), &root.join("renamed/lost"))?;
    let other = home.join("src/renamed/.git/worktrees/other");
    fs::create_dir_all(&other)?;
    fs::write(
        other.join("gitdir"),
        format!("{}\n", root.join("renamed/lost/.git").display()),
    )?;
    orphan(&home.join("src/large"), &root.join("large/lost"))?;
    fs::File::create(root.join("large/lost/dump"))?.set_len(100 << 20)?;
    age(&root, SystemTime::now() - Duration::from_secs(8 * 86_400))?;
    let git_dir = unreadable.join(".git");
    fs::set_permissions(&git_dir, fs::Permissions::from_mode(0o000))?;
    let log = recovery_command(&home, &["auto", "--only", "workspaces"], true);
    fs::set_permissions(&git_dir, fs::Permissions::from_mode(0o700))?;
    let log = log?;
    for (name, reason) in [
        ("gone", "is unavailable"),
        ("unreadable", "Permission denied"),
        ("inside", "would be removed too"),
        ("renamed", "is registered as"),
        ("large", "100 MiB recovery limit; largest: dump"),
    ] {
        let lost = root.join(name).join("lost");
        assert_eq!(fs::read_to_string(lost.join("note"))?, "only copy\n");
        assert!(
            log.lines()
                .any(|line| line.contains(lost.to_str().unwrap()) && line.contains(reason)),
            "{name}: {log}"
        );
    }
    Ok(())
}

#[test]
fn worktree_sharing_its_registration_folder_stays() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let home = temp.path().canonicalize()?;
    let job = home.join("dev/scratch/job");
    let bare = job.join("project.git");
    orphan(&home.join("src/project"), &home.join("src/lost"))?;
    fs::create_dir_all(&job)?;
    git(&home, &["clone", "-q", "--bare", "src/project", bare.to_str().unwrap()])?;
    git(&bare, &["worktree", "add", "-q", "worktrees/feature"])?;
    let note = bare.join("worktrees/feature/note");
    fs::write(&note, "unsaved\n")?;
    age(&job, SystemTime::now() - Duration::from_secs(8 * 86_400))?;
    let log = recovery_command(&home, &["auto", "--only", "workspaces"], true)?;
    assert!(note.exists(), "{log}");
    assert!(log.contains("worktrees/feature holds a checkout"), "{log}");
    Ok(())
}

#[test]
fn worktree_that_lost_its_own_registration_is_saved_or_kept() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let home = temp.path().canonicalize()?;
    let root = home.join(".local/share/opencode/worktree/project");
    let lost = root.join("lost");
    let project = home.join("src/project");
    orphan(&project, &lost)?;
    orphan(&home.join("src/other"), &lost.join(".scratch/nested"))?;
    fs::write(lost.join(".scratch/output"), "disposable")?;
    // Saving this worktree's edits adds a branch to the bare repository.
    git(
        &lost,
        &[
            "clone",
            "-q",
            "--bare",
            project.to_str().unwrap(),
            "mirror.git",
        ],
    )?;
    git(
        &lost.join("mirror.git"),
        &["worktree", "add", "-q", "--detach", "../linked"],
    )?;
    fs::write(lost.join("linked/note"), "linked copy\n")?;
    orphan(&home.join("src/gone"), &root.join("gone"))?;
    fs::remove_dir_all(home.join("src/gone"))?;
    // The moved repository still lists a worktree its replacement does not.
    let dev = home.join("dev");
    fs::create_dir(&dev)?;
    let clone = ["clone", "-q", "../src/project", "project"];
    git(&dev, &clone)?;
    git(
        &dev.join("project"),
        &["worktree", "add", "-q", "--detach", "../worktree"],
    )?;
    fs::rename(dev.join("project"), dev.join("moved"))?;
    git(&dev, &clone)?;
    fs::write(dev.join("worktree/note"), "only copy\n")?;
    let old = SystemTime::now() - Duration::from_secs(8 * 86_400);
    age(&root, old)?;
    age(&dev, old)?;
    // An edit in place changes no directory time.
    fs::write(lost.join("note"), "newer copy\n")?;
    let auto = || recovery_command(&home, &["auto", "--only", "workspaces"], true);
    let log = auto()?;
    assert!(lost.exists(), "{log}");
    age(&root, old)?;
    let log = auto()?;
    assert!(!lost.exists(), "{log}");
    assert!(
        log.contains(&format!("Not archiving {}", lost.join(".scratch").display())),
        "{log}"
    );
    for kept in [root.join("gone/note"), dev.join("worktree/note")] {
        assert_eq!(fs::read_to_string(kept)?, "only copy\n", "{log}");
    }
    assert!(log.contains("is unavailable"), "{log}");
    assert!(log.contains("no longer registers it"), "{log}");

    recovery_command(&home, &["restore", "lost"], true)?;
    let restored = home.join("lost-restored");
    for (files, note) in [
        ("repo-2/files", "newer copy\n"),
        ("repo-3/files", "only copy\n"),
    ] {
        let files = restored.join(files);
        assert_eq!(fs::read_to_string(files.join("note"))?, note);
        for separate in [".scratch", "mirror.git", "linked"] {
            assert!(!files.join(separate).exists(), "{separate}");
        }
    }
    assert_eq!(
        fs::read_to_string(restored.join("worktree/note"))?,
        "linked copy\n"
    );
    Ok(())
}

#[test]
fn nested_managed_worktree_saves_its_own_edits() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let home = temp.path().canonicalize()?;
    let project = home.join("dev/project");
    let parent = home.join("dev/parent");
    let child = parent.join(".scratch/child");
    fs::create_dir_all(&project)?;
    let git = |args: &[&str]| -> Result<String> {
        let output = Command::new("git")
            .args([
                "-c",
                "user.name=sweep",
                "-c",
                "user.email=sweep@example.invalid",
                "-c",
                "maintenance.auto=false",
            ])
            .args(args)
            .current_dir(&project)
            .output()?;
        ensure!(output.status.success(), "{args:?}: {output:?}");
        Ok(String::from_utf8(output.stdout)?.trim().to_owned())
    };
    git(&["init", "--quiet"])?;
    fs::write(project.join(".gitignore"), "/.scratch/\n")?;
    fs::write(project.join("note"), "original\n")?;
    git(&["add", "."])?;
    git(&["commit", "-qm", "initial"])?;
    git(&["worktree", "add", "-qb", "parent", parent.to_str().unwrap()])?;
    fs::create_dir(parent.join(".scratch"))?;
    git(&["worktree", "add", "-qb", "child", child.to_str().unwrap()])?;
    fs::write(child.join("note"), "keep this edit\n")?;
    let old = SystemTime::now() - Duration::from_secs(5 * 86_400);
    age(&parent, old)?;
    age(&project.join(".git/worktrees"), old)?;

    let run = |args: &[&str]| -> Result<String> {
        let output = Command::new(env!("CARGO_BIN_EXE_host-tools"))
            .arg("sweep")
            .args(args)
            .current_dir(&home)
            .isolated(&home)
            .env("STATE_DIRECTORY", home.join("state"))
            .env("XDG_DATA_HOME", home.join("data"))
            .output()?;
        ensure!(output.status.success(), "{args:?}: {output:?}");
        Ok(String::from_utf8(output.stdout)?)
    };
    let preview = run(&["clean", "--within", "3d", "--dry-run"])?;
    assert!(preview.contains("Remove 1 workspace ("), "{preview}");
    assert!(preview.contains("dev/parent/.scratch/child"));
    let cleaned = run(&["clean", "--within", "3d", "--yes"])?;
    assert!(parent.is_dir(), "{cleaned}");
    assert!(!child.exists(), "{cleaned}");
    let saved = git(&["branch", "--list", "--format=%(refname)", "sweep/wip/*"])?;
    assert_eq!(git(&["show", &format!("{saved}:note")])?, "keep this edit");

    age(&parent, old)?;
    run(&["clean", "--within", "3d", "--yes"])?;
    assert!(!parent.exists());
    run(&["restore", "child"])?;
    let recovered = home.join("child-restored/worktree");
    assert_eq!(
        fs::read_to_string(recovered.join("note"))?,
        "keep this edit\n"
    );
    assert_eq!(git(&["show", "HEAD:note"])?, "original");
    assert_eq!(git(&["show", &format!("{saved}:note")])?, "keep this edit");
    assert_eq!(
        git(&[
            "-C",
            recovered.to_str().unwrap(),
            "rev-parse",
            "--abbrev-ref",
            "HEAD"
        ])?,
        "HEAD"
    );
    Ok(())
}

#[test]
fn timer_exits_successfully_when_cleanup_holds_the_lock() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let state = temp.path().join("state");
    fs::create_dir(&state)?;
    let lock = fs::File::create(state.join("lock"))?;
    lock.lock()?;
    // Keep an implementation that blocks on the lock from hanging the suite.
    let output = Command::new("timeout")
        .args(["5s", env!("CARGO_BIN_EXE_host-tools"), "sweep", "auto"])
        .isolated(temp.path())
        .env("STATE_DIRECTORY", &state)
        .output()?;
    assert!(output.status.success(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("another sweep command holds the lock")
    );
    Ok(())
}

#[test]
fn dependency_discovery_respects_manual_confirmation() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let home = temp.path().canonicalize()?;
    let scratch = home.join("dev/scratch");
    fs::create_dir_all(&scratch)?;
    let git = |cwd: &Path, args: &[&str]| -> Result<()> {
        let output = Command::new("git").current_dir(cwd).args(args).output()?;
        ensure!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(())
    };
    let run = |args: &[&str]| -> Result<String> {
        let output = Command::new(env!("CARGO_BIN_EXE_host-tools"))
            .arg("sweep")
            .args(args)
            .current_dir(&home)
            .isolated(&home)
            .env("XDG_DATA_HOME", home.join("data"))
            .env("STATE_DIRECTORY", home.join("state"))
            .output()?;
        ensure!(
            output.status.success(),
            "{args:?}: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ))
    };
    let old = SystemTime::now() - Duration::from_secs(8 * 86_400);

    for (name, args) in [
        ("manual", &["clean", "--yes"][..]),
        ("automatic", &["auto"][..]),
        ("native", &["auto"][..]),
    ] {
        let parent = scratch.join(name);
        let child = scratch.join(format!("{name}-dependent"));
        let bare = parent.join("target/source.git");
        fs::create_dir_all(&bare)?;
        git(&bare, &["init", "--bare", "--quiet"])?;
        git(
            &bare,
            &[
                "worktree",
                "add",
                "--quiet",
                "--orphan",
                child.to_str().unwrap(),
            ],
        )?;
        fs::write(child.join("checkpoint.txt"), "preserve this checkpoint\n")?;
        git(&child, &["add", "checkpoint.txt"])?;
        git(
            &child,
            &[
                "-c",
                "user.name=sweep",
                "-c",
                "user.email=sweep@example.invalid",
                "-c",
                "maintenance.auto=false",
                "commit",
                "--no-gpg-sign",
                "-m",
                "checkpoint",
            ],
        )?;
        age(&parent, old)?;
        age(&child, old)?;
        if name == "native" {
            git(&bare, &["worktree", "remove", child.to_str().unwrap()])?;
            assert!(!bare.join("worktrees").exists());
            age(&parent, old)?;
        }
        let output = run(args)?;
        assert!(
            !child.exists(),
            "{name}: dependent should be removed\n{output}"
        );
        assert_eq!(
            parent.exists(),
            name == "manual",
            "{name}: only automatic cleanup may reconsider a blocked parent\n{output}"
        );
        if name != "manual" {
            let entries: Vec<Value> =
                serde_json::from_slice(&fs::read(home.join("state/saved.json"))?)?;
            let bundle = entries
                .iter()
                .find(|entry| entry["workspace"].as_str() == parent.to_str())
                .and_then(|entry| entry["place"]["file"].as_str())
                .expect("missing recovery bundle");
            let restored = home.join(format!("{name}-restored.git"));
            git(
                &home,
                &["clone", "--mirror", bundle, restored.to_str().unwrap()],
            )?;
            git(
                &restored,
                &[
                    "cat-file",
                    "-e",
                    &format!("{name}-dependent:checkpoint.txt"),
                ],
            )?;
        }
    }
    Ok(())
}

#[test]
fn shallow_recoveries_keep_distinct_archives_and_ignore_the_callers_objects() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let home = temp.path().canonicalize()?;
    let upstream = home.join("upstream");
    let workspace = home.join("dev/scratch/job");
    fs::create_dir_all(&upstream)?;
    fs::create_dir_all(&workspace)?;
    let run = |command: &mut Command| -> Result<Vec<u8>> {
        let output = command.output()?;
        ensure!(
            output.status.success(),
            "{command:?}: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(output.stdout)
    };
    run(Command::new("git")
        .current_dir(&upstream)
        .args(["init", "-b", "main"]))?;
    for message in ["parent", "tip"] {
        run(Command::new("git").current_dir(&upstream).args([
            "-c",
            "user.name=sweep",
            "-c",
            "user.email=sweep@example.invalid",
            "-c",
            "maintenance.auto=false",
            "commit",
            "--no-gpg-sign",
            "--allow-empty",
            "-m",
            message,
        ]))?;
    }
    let mut expected = BTreeMap::new();
    for name in ["first", "second"] {
        // Both clones use the same recovery filename stem.
        let parent = workspace.join(name);
        fs::create_dir(&parent)?;
        let source = parent.join("shallow");
        run(Command::new("git")
            .current_dir(&parent)
            .args(["clone", "--depth=1", "--revision=refs/heads/main"])
            .arg(format!("file://{}", upstream.display()))
            .arg(&source))?;
        run(Command::new("git").current_dir(&source).args([
            "-c",
            "user.name=sweep",
            "-c",
            "user.email=sweep@example.invalid",
            "-c",
            "maintenance.auto=false",
            "commit",
            "--no-gpg-sign",
            "--allow-empty",
            "-m",
            name,
        ]))?;
        let head = run(Command::new("git")
            .current_dir(&source)
            .args(["rev-parse", "HEAD"]))?;
        expected.insert(head, fs::read(source.join(".git/shallow"))?);
    }
    age(
        &workspace,
        SystemTime::now() - Duration::from_secs(2 * 86_400),
    )?;
    run(Command::new(env!("CARGO_BIN_EXE_host-tools"))
        .args([
            "sweep",
            "clean",
            "--only",
            "workspaces",
            "--older-than",
            "1d",
            "--yes",
        ])
        .current_dir(&home)
        .isolated(&home)
        .env("XDG_DATA_HOME", home.join("data"))
        .env("STATE_DIRECTORY", home.join("state"))
        .env(
            "GIT_OBJECT_DIRECTORY",
            workspace.join("first/shallow/.git/objects"),
        ))?;
    assert!(!workspace.exists());

    let entries: Vec<Value> = serde_json::from_slice(&fs::read(home.join("state/saved.json"))?)?;
    assert_eq!(entries.len(), expected.len());
    run(Command::new(env!("CARGO_BIN_EXE_host-tools"))
        .args(["sweep", "restore", "dev/scratch/job"])
        .current_dir(&home)
        .isolated(&home)
        .env("XDG_DATA_HOME", home.join("data"))
        .env("STATE_DIRECTORY", home.join("state"))
        .env(
            "GIT_OBJECT_DIRECTORY",
            workspace.join("first/shallow/.git/objects"),
        ))?;
    for (entry, root) in entries.iter().zip(["job-restored", "job-restored/repo-2"]) {
        assert_eq!(entry["place"]["kind"], "shallow_archive");
        let restored = home.join(root).join("restored.git");
        run(Command::new("git")
            .current_dir(&restored)
            .args(["fsck", "--full", "--no-dangling"]))?;
        let head = run(Command::new("git")
            .current_dir(&restored)
            .args(["rev-parse", "HEAD"]))?;
        assert_eq!(
            run(Command::new("git")
                .current_dir(home.join(root).join("worktree"))
                .args(["rev-parse", "HEAD"]))?,
            head
        );
        let shallow = expected.remove(&head).context("unexpected recovery HEAD")?;
        assert_eq!(fs::read(restored.join("shallow"))?, shallow);
    }
    Ok(())
}

#[test]
fn idle_build_directories_go_after_three_days() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let home = temp.path().canonicalize()?;
    let scratch = home.join("dev/scratch");
    let build = |workspace: &str, target: &str| -> Result<std::path::PathBuf> {
        let target = scratch.join(workspace).join(target);
        fs::create_dir_all(target.join("debug/deps"))?;
        fs::write(target.join(".rustc_info.json"), "{}")?;
        fs::write(target.join("debug/.cargo-lock"), "")?;
        fs::write(target.join("debug/deps/libx.rlib"), "x")?;
        Ok(target)
    };
    let idle = build("idle", "target")?;
    let package = build("idle", "web/node_modules/pkg/target")?;
    let edited = build("edited", "target")?;
    let building = build("building", "target")?;
    let old = SystemTime::now() - Duration::from_secs(4 * 86_400);
    age(&scratch, old)?;
    fs::write(scratch.join("edited/main.rs"), "fn main() {}\n")?;
    let lock = fs::File::options()
        .write(true)
        .open(building.join("debug/.cargo-lock"))?;
    lock.lock()?;

    let run = |args: &[&str]| -> Result<String> {
        let output = Command::new(env!("CARGO_BIN_EXE_host-tools"))
            .arg("sweep")
            .args(args)
            .current_dir(&home)
            .isolated(&home)
            .env("STATE_DIRECTORY", home.join("state"))
            .output()?;
        ensure!(
            output.status.success(),
            "{args:?}: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(String::from_utf8(output.stdout)?)
    };
    let preview = run(&["clean", "--only", "builds", "--dry-run"])?;
    assert!(preview.contains("dev/scratch/idle/target"), "{preview}");
    assert!(
        !preview.contains("edited") && !preview.contains("building"),
        "{preview}"
    );
    let rows: Vec<Value> = serde_json::from_str(&run(&["status", "--only", "builds", "--json"])?)?;
    let row = |path: &str| rows.iter().find(|row| row["path"] == path).unwrap();
    let recent = row("dev/scratch/edited/target");
    assert_eq!(recent["state"], "later");
    // Eligibility is three days after the edit; the hourly run can round up.
    let eligible = chrono::DateTime::parse_from_rfc3339(recent["eligible_at"].as_str().unwrap())?;
    let edit = fs::metadata(scratch.join("edited/main.rs"))?.modified()?;
    let expected = chrono::DateTime::<chrono::Utc>::from(edit) + chrono::Duration::days(3);
    assert_eq!(eligible.timestamp(), expected.timestamp());
    assert_eq!(row("dev/scratch/building/target")["state"], "waiting");
    assert!(idle.exists(), "a preview deletes nothing");

    // `auto` would take the whole idle workspace.
    run(&["clean", "--only", "builds", "--yes"])?;
    assert!(!idle.exists(), "the idle workspace's build goes");
    assert!(package.exists(), "package caches stay");
    assert!(edited.exists(), "a recent edit keeps the build");
    assert!(building.exists(), "a running build keeps its directory");
    let kept = scratch.join("idle");
    // Deleting the build moves the folder's time but is no addition; this
    // fresh fixture cannot show that, `tree_scan`'s removal test does.
    assert!(kept.exists(), "the workspace stays for its own retention");
    drop(lock);
    Ok(())
}

#[test]
fn unused_build_directories_leave_busy_and_held_workspaces() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let home = temp.path().canonicalize()?;
    let scratch = home.join("dev/scratch");
    let old = SystemTime::now() - Duration::from_secs(4 * 86_400);
    let build = |path: &str, read: SystemTime| -> Result<std::path::PathBuf> {
        let target = scratch.join(path);
        fs::create_dir_all(target.join("debug"))?;
        fs::write(target.join("debug/app"), "x")?;
        let marker = target.join(".rustc_info.json");
        fs::write(&marker, "{}")?;
        age(&target, old)?;
        fs::File::open(marker)?.set_times(fs::FileTimes::new().set_accessed(read))?;
        Ok(target)
    };
    let now = SystemTime::now();
    let busy = build("busy/target", old)?;
    let held = build("held/target", old)?;
    let read = build("held/read-target", now)?;
    let written = build("held/written-target", old)?;
    fs::write(written.join("debug/app"), "new")?;
    let named = build("held/named-target", old)?;
    let outer = build("held/outer-target", old)?;
    build("held/outer-target/lane", now)?;
    fs::File::open(&outer)?.set_modified(old)?;
    fs::write(scratch.join("busy/main.rs"), "fn main() {}\n")?;
    let unpacked = build("busy/registry/unpacked-1.0.0/docs", old)?;
    fs::write(unpacked.with_file_name(".cargo-ok"), "")?;
    let vendored = build("busy/vendor/vendored/docs", old)?;
    fs::write(vendored.with_file_name(".cargo-checksum.json"), "{}")?;

    let run = |args: &[&str]| -> Result<String> {
        let output = Command::new(env!("CARGO_BIN_EXE_host-tools"))
            .arg("sweep")
            .args(args)
            .current_dir(&home)
            .isolated(&home)
            .env("STATE_DIRECTORY", home.join("state"))
            .output()?;
        ensure!(
            output.status.success(),
            "{args:?}: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(String::from_utf8(output.stdout)?)
    };
    run(&["keep", "dev/scratch/held"])?;
    run(&["keep", "dev/scratch/held/named-target/debug/app"])?;
    run(&["auto"])?;
    assert!(!busy.exists(), "an edit elsewhere does not keep it");
    assert!(!held.exists(), "a hold on the workspace does not keep it");
    assert!(read.exists(), "a recent Cargo run keeps it");
    assert!(written.exists(), "a recent write keeps it");
    assert!(named.exists(), "a hold inside keeps it");
    assert!(outer.exists(), "a recent Cargo run in a nested one keeps it");
    assert!(unpacked.exists(), "crate sources stay");
    assert!(vendored.exists(), "vendored crate sources stay");
    assert!(scratch.join("busy/main.rs").exists());
    Ok(())
}

#[test]
fn trash_and_caches_go_after_their_retention() -> Result<()> {
    // Desktop cleanup only touches writable local disks, not the tmpfs `/tmp`.
    let temp = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR"))?;
    let home = temp.path().canonicalize()?;
    let trash = home.join(".local/share/Trash");
    let old = SystemTime::now() - Duration::from_secs(10 * 86_400);
    let deleted = |name: &str, date: &str| -> Result<()> {
        fs::create_dir_all(trash.join("files").join(name))?;
        fs::write(trash.join("files").join(name).join("data"), "x")?;
        fs::create_dir_all(trash.join("info"))?;
        fs::write(
            trash.join("info").join(format!("{name}.trashinfo")),
            format!("[Trash Info]\nPath=/somewhere/{name}\nDeletionDate={date}\n"),
        )?;
        Ok(())
    };
    deleted("old%20one", "2020-01-02T03:04:05")?;
    let today = chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string();
    deleted("fresh", &today)?;
    // Records whose names would point at `files/` or the Trash itself.
    for record in [".trashinfo", "..trashinfo", "...trashinfo"] {
        fs::write(
            trash.join("info").join(record),
            "[Trash Info]\nPath=/x\nDeletionDate=2020-01-02T03:04:05\n",
        )?;
    }
    fs::write(
        trash.join("directorysizes"),
        "1 1577934245000 old%2520one\n1 1577934245000 fresh\n",
    )?;
    let staging = home.join(".cache/bun/@t@");
    fs::create_dir_all(&staging)?;
    fs::write(staging.join("old.pile"), "x")?;
    fs::File::open(staging.join("old.pile"))?.set_modified(old)?;
    fs::write(staging.join("new.pile"), "x")?;
    let npm = home.join(".npm/_cacache");
    fs::create_dir_all(npm.join("content"))?;
    fs::write(npm.join("content/blob"), "x")?;
    age(&npm, SystemTime::now() - Duration::from_secs(40 * 86_400))?;

    let run = |args: &[&str]| -> Result<String> {
        let output = Command::new(env!("CARGO_BIN_EXE_host-tools"))
            .arg("sweep")
            .args(args)
            .current_dir(&home)
            .isolated(&home)
            .env("STATE_DIRECTORY", home.join("state"))
            .output()?;
        ensure!(
            output.status.success(),
            "{args:?}: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(String::from_utf8(output.stdout)?)
    };
    let status = run(&["status", "--only", "trash,caches", "--json"])?;
    let rows: Vec<Value> = serde_json::from_str(&status)?;
    let mut due: Vec<_> = rows
        .iter()
        .filter(|row| row["state"] == "due")
        .map(|row| row["category"].as_str().unwrap_or_default())
        .collect();
    due.sort_unstable();
    assert_eq!(due, ["caches", "caches", "trash"], "{status}");
    assert!(
        rows.iter().all(|row| row["category"] != "workspaces"),
        "--only narrows the listing: {status}"
    );

    run(&["clean", "--only", "trash", "--yes"])?;
    assert!(!trash.join("files/old%20one").exists(), "old Trash goes");
    assert!(!trash.join("info/old%20one.trashinfo").exists());
    assert!(trash.join("files/fresh").exists(), "recent Trash stays");
    assert_eq!(
        fs::read_to_string(trash.join("directorysizes"))?,
        "1 1577934245000 fresh\n"
    );
    assert!(
        staging.join("old.pile").exists(),
        "--only trash leaves caches"
    );

    run(&["clean", "--yes"])?;
    assert!(!staging.join("old.pile").exists(), "old Bun leftovers go");
    assert!(staging.join("new.pile").exists(), "recent Bun files stay");
    assert!(!npm.exists(), "an npm cache unused for 30 days goes");
    Ok(())
}

#[test]
fn checkout_scratch_goes_only_on_request_but_old_nix_links_go_hourly() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let home = temp.path().canonicalize()?;
    let checkout = home.join("dev/group/project");
    let scratch = checkout.join(".scratch");
    fs::create_dir_all(&scratch)?;
    git(&checkout, &["init", "--quiet"])?;
    git(&checkout, &["commit", "--allow-empty", "-qm", "root"])?;
    for name in ["old", "held", "shared", "edited", "fresh"] {
        fs::create_dir_all(scratch.join(name).join("data"))?;
        fs::write(scratch.join(name).join("notes.md"), name)?;
        fs::write(scratch.join(name).join("data/disk.img"), [1; 64 * 1024])?;
    }
    let roots = home.join(".nix-roots");
    fs::create_dir(&roots)?;
    let link = |path: &Path, name: &str| -> Result<()> {
        symlink(format!("/nix/store/{name}"), path)?;
        symlink(path, roots.join(name))?;
        Ok(())
    };
    let backdate = |path: &Path| -> Result<()> {
        let status = Command::new("touch")
            .args(["--no-dereference", "--date=10 days ago"])
            .arg(path)
            .status()?;
        ensure!(status.success(), "touch {}", path.display());
        Ok(())
    };
    let old_link = scratch.join("fresh/data/out");
    let root_link = checkout.join("result");
    let new_link = scratch.join("result-new");
    // Registered, but another tool's state rather than a build in a checkout.
    let other_link = home.join("dev/group/result");
    link(&old_link, "nested")?;
    link(&root_link, "root")?;
    link(&new_link, "new")?;
    link(&other_link, "other")?;
    for path in [&old_link, &root_link, &other_link] {
        backdate(path)?;
    }
    let old = SystemTime::now() - Duration::from_secs(40 * 86_400);
    let worktree = scratch.join("shared/worktree");
    git(
        &checkout,
        &["worktree", "add", "-qb", "topic", worktree.to_str().unwrap()],
    )?;
    age(&checkout.join(".git/worktrees"), old)?;
    for name in ["old", "held", "shared", "edited"] {
        age(&scratch.join(name), old)?;
    }
    // Rewriting a file in place, as a VM does, leaves its folder's time alone.
    fs::write(scratch.join("edited/data/disk.img"), "today")?;

    let run = |args: &[&str]| recovery_command(&home, args, true);
    run(&["keep", "dev/group/project/.scratch/held/notes.md"])?;
    run(&["keep", "dev/group/project/.scratch/shared/notes.md"])?;
    let shorter = "dev/group/project/.scratch/shared/data/disk.img";
    run(&["keep", shorter, "--for", "1h"])?;
    assert!(
        run(&["keep"])?.contains(".scratch/shared  until `sweep unkeep`"),
        "a shorter hold in the same folder leaves the longer one"
    );
    let rows: Vec<Value> = serde_json::from_str(&run(&["status", "--json"])?)?;
    let folders: Vec<_> = rows
        .iter()
        .filter(|row| row["kind"] == "checkout scratch")
        .collect();
    assert_eq!(folders.len(), 1, "one row per checkout: {rows:?}");
    assert_eq!(folders[0]["state"], "waiting");
    assert_eq!(folders[0]["path"], "dev/group/project/.scratch");

    run(&["clean", "--yes"])?;
    assert!(root_link.symlink_metadata().is_err(), "old result goes");
    assert!(old_link.symlink_metadata().is_err(), "nested link goes");
    assert!(new_link.symlink_metadata().is_ok(), "recent link stays");
    assert!(other_link.symlink_metadata().is_ok(), "other link stays");
    run(&["auto"])?;
    assert!(
        scratch.join("old/notes.md").exists(),
        "neither the timer nor a general cleanup removes checkout scratch"
    );
    assert!(worktree.exists(), "the folder's hold covers its worktree");

    let preview = run(&["clean", "--only", "scratch", "--yes"])?;
    assert!(
        preview.contains("largest file: data/disk.img"),
        "the preview names what is not saved: {preview}"
    );
    assert!(!scratch.join("old").exists(), "asked for, the old one goes");
    assert!(scratch.join("held/notes.md").exists(), "a hold protects it");
    assert!(
        scratch.join("edited/data/disk.img").exists(),
        "a file rewritten in place counts as recent work"
    );
    assert!(scratch.join("fresh/notes.md").exists(), "recent work stays");
    run(&["restore", "old", "--into", "back"])?;
    assert_eq!(fs::read_to_string(home.join("back/notes.md"))?, "old");
    Ok(())
}
