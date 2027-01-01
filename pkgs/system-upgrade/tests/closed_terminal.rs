//! Runs the program itself, as losing its terminal affects more than its loop.

use std::{
    env, fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const PARU: &str = "#!/bin/sh
trap 'exit 0' INT
pacman -c 'trap \"echo stopped; exit 1\" INT HUP
    echo Processing package changes...; sleep 1; touch \"$STARTED\"; sleep 2; echo hooks done'
sleep 60
";

fn wait_for(what: &str, reached: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !reached() {
        assert!(Instant::now() < deadline, "{what} never happened");
        thread::sleep(Duration::from_millis(20));
    }
}

fn logs(state: &Path) -> String {
    let files = fs::read_dir(state.join("system-upgrade"));
    let files = files.into_iter().flatten().flatten();
    files
        .map(|file| fs::read_to_string(file.path()).unwrap())
        .collect()
}

#[test]
fn a_closed_terminal_lets_pacman_finish_installing() {
    let root = env::temp_dir().join(format!("system-upgrade-closed-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let paru = root.join("paru");
    fs::write(&paru, PARU).unwrap();
    fs::set_permissions(&paru, fs::Permissions::from_mode(0o755)).unwrap();
    let path = env::var("PATH").unwrap();
    let mut shells = env::split_paths(&path).map(|directory| directory.join("sh"));
    let shell = shells.find(|shell| shell.exists()).unwrap();
    symlink(&shell, root.join("pacman")).unwrap();

    let started = root.join("started");
    let mut terminal = Command::new("script")
        .args([
            "-qec",
            concat!(env!("CARGO_BIN_EXE_system-upgrade"), " aur"),
            "/dev/null",
        ])
        .env("PATH", format!("{}:{path}", root.display()))
        .env("SHELL", shell)
        .env("STARTED", &started)
        .env("XDG_STATE_HOME", &root)
        .env("XDG_RUNTIME_DIR", &root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    wait_for("the installation", || started.exists());
    terminal.kill().unwrap();
    terminal.wait().unwrap();

    wait_for("the end", || !logs(&root).is_empty());
    let logs = logs(&root);
    assert!(
        logs.contains("hooks done") && !logs.contains("stopped"),
        "{logs}"
    );
    fs::remove_dir_all(root).unwrap();
}
