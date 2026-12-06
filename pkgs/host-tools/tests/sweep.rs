use anyhow::{ensure, Context, Result};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs,
    os::unix::fs::symlink,
    path::Path,
    process::Command,
    time::{Duration, SystemTime},
};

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
            .env("HOME", &home)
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

    let rows: Vec<Value> = serde_json::from_str(&run(&home, &["status", "--json"])?)?;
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
fn ownerless_scratch_waits_seven_days_and_reports_eligibility() -> Result<()> {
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
            .env("HOME", &home)
            .env("STATE_DIRECTORY", home.join("state"))
            .output()?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(output.stdout)
    };

    age(4)?;
    let rows: Vec<Value> = serde_json::from_slice(&run(&["status", "--json"])?)?;
    let [row] = rows.as_slice() else {
        panic!("expected one workspace, got {rows:?}");
    };
    assert_eq!(row["state"], "later");
    assert_eq!(row["retention_days"], 7.0);
    assert!(row["eligible_at"].is_string());
    run(&["auto"])?;
    assert!(workspace.is_dir());
    age(8)?;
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
fn timer_exits_successfully_when_cleanup_holds_the_lock() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let state = temp.path().join("state");
    fs::create_dir(&state)?;
    let lock = fs::File::create(state.join("lock"))?;
    lock.lock()?;
    // Keep an implementation that blocks on the lock from hanging the suite.
    let output = Command::new("timeout")
        .args(["5s", env!("CARGO_BIN_EXE_host-tools"), "sweep", "auto"])
        .env("HOME", temp.path())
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
            .env("HOME", &home)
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
        .args(["sweep", "clean", "1d", "--yes"])
        .current_dir(&home)
        .env("HOME", &home)
        .env("XDG_DATA_HOME", home.join("data"))
        .env("STATE_DIRECTORY", home.join("state"))
        .env(
            "GIT_OBJECT_DIRECTORY",
            workspace.join("first/shallow/.git/objects"),
        ))?;
    assert!(!workspace.exists());

    let entries: Vec<Value> = serde_json::from_slice(&fs::read(home.join("state/saved.json"))?)?;
    assert_eq!(entries.len(), expected.len());
    for entry in &entries {
        assert_eq!(entry["place"]["kind"], "shallow_archive");
        let archive = entry["place"]["file"]
            .as_str()
            .context("saved recovery archive path")?;
        let extraction = tempfile::tempdir_in(&home)?;
        run(Command::new("tar").current_dir(extraction.path()).args([
            "--extract",
            "--keep-old-files",
            "--file",
            archive,
        ]))?;
        let restored = extraction.path().join("restored.git");
        run(Command::new("git")
            .current_dir(&restored)
            .args(["fsck", "--full", "--no-dangling"]))?;
        let head = run(Command::new("git")
            .current_dir(&restored)
            .args(["rev-parse", "HEAD"]))?;
        let shallow = expected.remove(&head).context("unexpected recovery HEAD")?;
        assert_eq!(fs::read(restored.join("shallow"))?, shallow);
    }
    Ok(())
}
