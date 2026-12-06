use anyhow::{Context, Result, ensure};
use std::{
    collections::HashSet,
    ffi::{CString, OsStr},
    fs::{self, File},
    io::{self, Read},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{ffi::OsStrExt, fs::MetadataExt},
    },
    path::Path,
};

// Apply to individual executables, never to an entire terminal/server cgroup:
// builds launched inside a protected session must remain eligible OOM victims.
const INTERACTIVE_SCORE: i32 = -900;
// A build that takes hours to redo, such as a release, sets this on itself before starting
// its tools, and they inherit it. It reads the value from `LONG_BUILD_FILE`, which exists
// only while this policy runs: on a host without the policy the same score would make the
// build the first victim instead. Among equal scores the kernel kills the largest process,
// which is that build's link step rather than a check another session reruns in a minute.
// With RAM plus swap near 110 GiB, the 500 points below other compilers outweigh about
// 55 GiB of size difference, while 100 points above ordinary processes keep the build a
// likelier victim than the desktop.
const LONG_BUILD_SCORE: i32 = 300;
// Inside the unit's `RuntimeDirectory`, which systemd removes when the policy stops.
const LONG_BUILD_FILE: &str = "long-build-score";

fn desired_score(executable: &OsStr, current: i32) -> i32 {
    let name = executable.as_bytes();
    match name.strip_suffix(b" (deleted)").unwrap_or(name) {
        b"rio" | b"wezterm-gui" => INTERACTIVE_SCORE,
        _ if current == LONG_BUILD_SCORE => current,
        b"rustc" | b"cc1" | b"cc1plus" | b"clang" | b"clang++" | b"gcc" | b"g++" | b"ld"
        | b"ld.lld" | b"lld" | b"rust-lld" | b"wasm-ld" | b"wasm-opt" | b"wasm-bindgen" => {
            current.max(800)
        }
        b"cargo" => current.max(500),
        // Linux inherits oom_score_adj across fork AND exec. Reserve this score
        // for interactive executables, not their shells and build scripts.
        _ if current == INTERACTIVE_SCORE => 200,
        _ => current,
    }
}

fn apply_process(path: &Path, uid: u32) -> Result<()> {
    // A held proc directory refers to this process identity even if its PID is
    // later reused. Access through the fd rather than reopening /proc/<pid>.
    let directory = File::open(path)?;
    if directory.metadata()?.uid() != uid {
        return Ok(());
    }
    let mut pinned =
        std::path::PathBuf::from(format!("/proc/self/fd/{}/exe", directory.as_raw_fd()));
    let executable_path = fs::read_link(&pinned).context("read executable")?;
    let executable = executable_path
        .file_name()
        .context("missing executable name")?;
    pinned.set_file_name("oom_score_adj");
    let current = fs::read_to_string(&pinned)?
        .trim()
        .parse()
        .context("invalid oom_score_adj")?;
    let desired = desired_score(executable, current);
    if desired != current {
        fs::write(pinned, desired.to_string()).context("write oom_score_adj")?;
        println!(
            "OOM priority: pid={} executable={} {current} -> {desired}",
            path.file_name().context("missing PID")?.display(),
            executable.to_string_lossy()
        );
    }
    Ok(())
}

/// `refused` holds the PIDs already logged as refusing access, so each is logged once.
fn sweep(proc: &Path, uid: u32, refused: &mut HashSet<u32>) -> Result<()> {
    let mut present = HashSet::new();
    for entry in fs::read_dir(proc)? {
        let entry = entry?;
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        present.insert(pid);
        if let Err(error) = apply_process(&entry.path(), uid) {
            match error
                .downcast_ref::<io::Error>()
                .and_then(io::Error::raw_os_error)
            {
                // A process can exit at any point during enumeration or /proc reads.
                Some(libc::ENOENT | libc::ESRCH) => {}
                // Some processes deny even this root policy, such as a game under Easy
                // Anti-Cheat. Leave that one process at its own score; exiting would stop
                // the policy for every other process for as long as it runs.
                Some(libc::EACCES | libc::EPERM) => {
                    if refused.insert(pid) {
                        // comm needs no ptrace access, unlike exe, so it names the process.
                        let name =
                            fs::read_to_string(entry.path().join("comm")).unwrap_or_default();
                        println!(
                            "OOM priority: pid={pid} name={} refused access, score unchanged: {error:#}",
                            name.trim()
                        );
                    }
                }
                _ => {
                    return Err(error).with_context(|| {
                        format!("set OOM priority for {}", entry.path().display())
                    });
                }
            }
        }
    }
    refused.retain(|pid| present.contains(pid));
    Ok(())
}

fn ticker() -> Result<File> {
    let fd = unsafe { libc::timerfd_create(libc::CLOCK_MONOTONIC, libc::TFD_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error()).context("create OOM policy timer");
    }
    let timer = unsafe { File::from_raw_fd(fd) };
    let interval = libc::timespec {
        tv_sec: 0,
        tv_nsec: 250_000_000,
    };
    let spec = libc::itimerspec {
        it_interval: interval,
        it_value: interval,
    };
    if unsafe { libc::timerfd_settime(fd, 0, &spec, std::ptr::null_mut()) } != 0 {
        return Err(io::Error::last_os_error()).context("arm OOM policy timer");
    }
    Ok(timer)
}

pub fn run(user: &str) -> Result<()> {
    ensure!(
        unsafe { libc::geteuid() } == 0,
        "OOM protection requires root"
    );
    let name = CString::new(user)?;
    // Resolve once before entering this single-threaded service loop.
    let account = unsafe { libc::getpwnam(name.as_ptr()) };
    ensure!(!account.is_null(), "Unknown OOM protection user: {user}");
    let uid = unsafe { (*account).pw_uid };
    ensure!(
        uid != 0,
        "OOM policy must target a non-root workstation user"
    );
    println!(
        "Protecting Rio/WezTerm for {user} (uid={uid}); interactive={INTERACTIVE_SCORE}, compilers=800, Cargo=500, long builds keep {LONG_BUILD_SCORE}; interval=250ms"
    );
    match std::env::var_os("RUNTIME_DIRECTORY") {
        Some(directory) => fs::write(
            Path::new(&directory).join(LONG_BUILD_FILE),
            format!("{LONG_BUILD_SCORE}\n"),
        )
        .context("advertising the long-build score")?,
        None => println!("No RUNTIME_DIRECTORY: long builds cannot find their score"),
    }
    let mut timer = ticker()?;
    let mut refused = HashSet::new();
    loop {
        sweep(Path::new("/proc"), uid, &mut refused)?;
        timer.read_exact(&mut [0_u8; 8])?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn process(root: &Path, pid: &str, exe: &str, score: i32) -> Result<std::path::PathBuf> {
        let path = root.join(pid);
        fs::create_dir(&path)?;
        symlink(exe, path.join("exe"))?;
        fs::write(path.join("oom_score_adj"), score.to_string())?;
        Ok(path)
    }

    fn score(path: &Path) -> Result<i32> {
        Ok(fs::read_to_string(path.join("oom_score_adj"))?.parse()?)
    }

    #[test]
    fn protection_does_not_follow_exec_into_builds_or_browsers() -> Result<()> {
        let root = tempfile::tempdir()?;
        let parent = process(root.path(), "11", "/usr/bin/rio", 200)?;
        let compiler = process(root.path(), "12", "/toolchain/bin/rustc", -900)?;
        let browser = process(root.path(), "13", "/usr/bin/helium", -900)?;
        let shell = process(root.path(), "14", "/usr/bin/nu", -900)?;
        let cargo = process(root.path(), "15", "/toolchain/bin/cargo", -900)?;
        let wezterm = process(root.path(), "16", "/usr/bin/wezterm-gui", 200)?;
        let deleted = process(root.path(), "17", "/usr/bin/rio (deleted)", 200)?;
        // Agent servers get the default treatment, including any -900 an older policy left.
        let agent = process(root.path(), "18", "/usr/bin/opencode", -900)?;
        sweep(root.path(), unsafe { libc::getuid() }, &mut HashSet::new())?;
        assert_eq!(score(&parent)?, -900);
        assert_eq!(score(&wezterm)?, -900);
        assert_eq!(score(&deleted)?, -900);
        assert_eq!(score(&compiler)?, 800);
        assert_eq!(score(&cargo)?, 500);
        assert_eq!(score(&browser)?, 200);
        assert_eq!(score(&shell)?, 200);
        assert_eq!(score(&agent)?, 200);
        // The same process can exec another binary without changing PID.
        fs::remove_file(parent.join("exe"))?;
        symlink("/usr/bin/bash", parent.join("exe"))?;
        sweep(root.path(), unsafe { libc::getuid() }, &mut HashSet::new())?;
        assert_eq!(score(&parent)?, 200);
        Ok(())
    }

    #[test]
    fn unrelated_priorities_and_other_users_are_preserved() -> Result<()> {
        let root = tempfile::tempdir()?;
        let unrelated = process(root.path(), "21", "/usr/bin/browser", 300)?;
        let reserved = process(root.path(), "22", "/usr/bin/agent", -750)?;
        let urgent = process(root.path(), "23", "/usr/bin/rustc", 1000)?;
        let terminal = process(root.path(), "24", "/usr/bin/rio", 200)?;
        let unusual = process(root.path(), "25", "/usr/bin/tool", -900)?;
        fs::remove_file(unusual.join("exe"))?;
        symlink(OsStr::from_bytes(b"/usr/bin/tool\xff"), unusual.join("exe"))?;
        let uid = unsafe { libc::getuid() };
        sweep(root.path(), uid + 1, &mut HashSet::new())?;
        assert_eq!(score(&terminal)?, 200);
        assert_eq!(score(&unusual)?, -900);
        sweep(root.path(), uid, &mut HashSet::new())?;
        assert_eq!(score(&unrelated)?, 300);
        assert_eq!(score(&reserved)?, -750);
        assert_eq!(score(&urgent)?, 1000);
        assert_eq!(score(&terminal)?, -900);
        assert_eq!(score(&unusual)?, 200);
        Ok(())
    }

    #[test]
    fn long_builds_keep_their_own_score_below_other_compilers() -> Result<()> {
        let root = tempfile::tempdir()?;
        let release = [
            process(root.path(), "41", "/toolchain/bin/rustc", LONG_BUILD_SCORE)?,
            process(root.path(), "42", "/toolchain/bin/cargo", LONG_BUILD_SCORE)?,
            process(root.path(), "43", "/usr/bin/wasm-opt", LONG_BUILD_SCORE)?,
            process(root.path(), "44", "/usr/bin/just", LONG_BUILD_SCORE)?,
        ];
        let check = process(root.path(), "45", "/toolchain/bin/rustc", 200)?;
        // A protected terminal started from a long build is still interactive.
        let terminal = process(root.path(), "46", "/usr/bin/rio", LONG_BUILD_SCORE)?;
        sweep(root.path(), unsafe { libc::getuid() }, &mut HashSet::new())?;
        for process in &release {
            assert_eq!(score(process)?, LONG_BUILD_SCORE);
        }
        assert_eq!(score(&check)?, 800);
        assert_eq!(score(&terminal)?, INTERACTIVE_SCORE);
        Ok(())
    }

    #[test]
    fn a_process_that_refuses_access_does_not_stop_the_policy() -> Result<()> {
        let root = tempfile::tempdir()?;
        let guarded = process(root.path(), "51", "/games/protected", -900)?;
        let compiler = process(root.path(), "52", "/toolchain/bin/rustc", 0)?;
        let mut permissions = fs::metadata(guarded.join("oom_score_adj"))?.permissions();
        permissions.set_readonly(true);
        fs::set_permissions(guarded.join("oom_score_adj"), permissions)?;
        if fs::write(guarded.join("oom_score_adj"), "-900").is_ok() {
            // Root ignores the file mode, so it cannot model a refused write.
            return Ok(());
        }
        let mut refused = HashSet::new();
        sweep(root.path(), unsafe { libc::getuid() }, &mut refused)?;
        assert_eq!(score(&guarded)?, -900);
        assert_eq!(score(&compiler)?, 800);
        assert_eq!(refused, HashSet::from([51]));
        fs::remove_dir_all(&compiler)?;
        sweep(root.path(), unsafe { libc::getuid() }, &mut refused)?;
        assert_eq!(refused, HashSet::from([51]));
        let mut permissions = fs::metadata(guarded.join("oom_score_adj"))?.permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        permissions.set_readonly(false);
        fs::set_permissions(guarded.join("oom_score_adj"), permissions)?;
        fs::remove_dir_all(&guarded)?;
        sweep(root.path(), unsafe { libc::getuid() }, &mut refused)?;
        assert!(refused.is_empty(), "exited PIDs are forgotten");
        Ok(())
    }

    #[test]
    fn exited_processes_are_benign_but_invalid_state_is_an_error() -> Result<()> {
        let root = tempfile::tempdir()?;
        fs::create_dir(root.path().join("31"))?;
        sweep(root.path(), unsafe { libc::getuid() }, &mut HashSet::new())?;
        let invalid = process(root.path(), "32", "/usr/bin/rio", 200)?;
        fs::write(invalid.join("oom_score_adj"), "invalid")?;
        assert!(sweep(root.path(), unsafe { libc::getuid() }, &mut HashSet::new()).is_err());
        assert_eq!(desired_score(OsStr::new("rio-helper"), 200), 200);
        assert_eq!(desired_score(OsStr::new("opencode"), 200), 200);
        Ok(())
    }
}
