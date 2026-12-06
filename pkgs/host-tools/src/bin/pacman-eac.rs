use anyhow::{Context, Result, ensure};
use std::{env, ffi::OsString, os::unix::process::CommandExt, process::Command};

fn main() -> Result<()> {
    let args: Vec<OsString> = env::args_os().skip(1).collect();
    if unsafe { libc::geteuid() } == 0 && refreshes_host_repositories(&args) {
        eprintln!(":: Checking for CachyOS EAC kernel updates...");
        let status = Command::new("/usr/bin/systemctl")
            .args(["start", "arch-eac-repo.service"])
            .status()
            .context("start arch-eac-repo.service")?;
        ensure!(
            status.success(),
            "CachyOS EAC repository refresh failed; see journalctl -u arch-eac-repo.service"
        );
    }

    Err(Command::new("/usr/bin/pacman").args(args).exec()).context("run pacman")
}

fn refreshes_host_repositories(args: &[OsString]) -> bool {
    // Paru puts PacmanConf before the long operation and separate flags.
    let args = match args {
        [option, config, rest @ ..] if option == "--config" && config == "/etc/pacman.conf" => rest,
        _ => args,
    };
    let Some((operation, options)) = args.split_first() else {
        return false;
    };
    if operation != "--sync" {
        return false;
    }

    let mut refresh = false;
    for option in options.iter().take_while(|option| *option != "--") {
        let flag = option.as_encoded_bytes();
        let name = flag.split(|&byte| byte == b'=').next().unwrap_or(flag);
        match name {
            b"-y" | b"--refresh" => refresh = true,
            b"--config" | b"--dbpath" | b"--root" | b"--sysroot" | b"-h" | b"--help" => {
                return false;
            }
            _ if name.starts_with(b"-b") || name.starts_with(b"-r") => return false,
            _ => {}
        }
    }
    refresh
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refreshes_only_paru_host_syncs_with_refresh() {
        let cases: &[(&[&str], bool)] = &[
            (&["--sync", "-y", "-u", "--"], true),
            (&["--sync", "--refresh", "--"], true),
            (&["--sync", "-y", "-y", "-u", "--"], true),
            (&["--sync", "-u", "--"], false),
            (&["--sync", "--", "-y"], false),
            (&["--query", "-y", "--"], false),
            (
                &["--config", "/etc/pacman.conf", "--sync", "-y", "--"],
                true,
            ),
            (
                &["--config", "/test/pacman.conf", "--sync", "-y", "--"],
                false,
            ),
            (&["--sync", "-y", "--dbpath=/test/db", "--"], false),
            (&["--sync", "-y", "--sysroot=/test", "--"], false),
            (&["--sync", "-y", "-r/test", "--"], false),
            (&["--sync", "-y", "--help", "--"], false),
        ];
        for &(args, expected) in cases {
            let options: Vec<_> = args.iter().map(OsString::from).collect();
            assert_eq!(refreshes_host_repositories(&options), expected, "{args:?}");
        }
    }
}
