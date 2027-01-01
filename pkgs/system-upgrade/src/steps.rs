//! What an upgrade runs.
//!
//! Agent CLIs (OpenCode, Codex, Claude, T3) and Sleev keep their own updaters,
//! since upgrading them can interrupt running sessions. Copies that pacman owns
//! are still upgraded with the system.

use std::{
    collections::BTreeMap,
    env, fs,
    os::unix::process::{CommandExt, ExitStatusExt},
    path::PathBuf,
    process::{Command, ExitStatus, exit},
    sync::{Arc, atomic::AtomicBool},
};

use anyhow::{Context, Result, bail};

pub struct Step {
    pub name: &'static str,
    /// Without these tools, the step is left out.
    pub tools: &'static [&'static str],
    /// Steps that must have ended before this one starts.
    pub after: &'static [&'static str],
    /// The one of them that must also have succeeded.
    pub requires: Option<&'static str>,
    pub run: Run,
    /// Output that means failure even if the tool exits 0, and why.
    pub reject: Option<(&'static str, &'static str)>,
}

pub enum Run {
    Program(&'static str, &'static [&'static str]),
    /// Work of our own around a tool, run by this program inside the pane.
    Inside(fn() -> Result<()>),
}

/// Pacman prints one of these before its first change to the system. Until then,
/// it can be stopped without a trace.
pub const INSTALLING: [&str; 2] = [
    "Running pre-transaction hooks",
    "Processing package changes",
];

const PLAIN: Step = Step {
    name: "",
    tools: &[],
    after: &[],
    requires: None,
    run: Run::Program("", &[]),
    reject: None,
};

/// Pacman replaces runtimes and libraries that most tools load, so only static
/// binaries run beside it.
pub const STEPS: &[Step] = &[
    Step {
        name: "pacman",
        tools: &["paru"],
        run: Run::Program("paru", &["-Syu", "--repo", "--noconfirm"]),
        ..PLAIN
    },
    Step {
        name: "uv",
        tools: &["uv"],
        run: Run::Program("uv", &["tool", "upgrade", "--all"]),
        ..PLAIN
    },
    Step {
        name: "gh",
        tools: &["gh"],
        run: Run::Program("gh", &["extension", "upgrade", "--all"]),
        ..PLAIN
    },
    // Dependencies come from the databases pacman just refreshed, so without
    // its upgrade they could be too new for the rest of the system.
    Step {
        name: "aur",
        tools: &["paru"],
        after: &["pacman"],
        requires: Some("pacman"),
        run: Run::Program("paru", &["-Sua", "--noconfirm"]),
        ..PLAIN
    },
    // AUR packages can build with the toolchain this replaces.
    Step {
        name: "rustup",
        tools: &["rustup"],
        after: &["pacman", "aur"],
        run: Run::Program("rustup", &["update"]),
        ..PLAIN
    },
    // Use Arch's cargo-update: the crates.io build of 22.1.8 lacks HTTPS for git
    // packages (https://github.com/nabijaczleweli/cargo-update/issues/350).
    Step {
        name: "cargo",
        tools: &["cargo-install-update"],
        after: &["pacman", "aur", "rustup"],
        run: Run::Inside(cargo),
        // It lists a repository it cannot check as needing no update.
        reject: Some(("git error:", "could not check some git packages")),
        ..PLAIN
    },
    // Plugins must match the installed Nushell, so they wait for a retry when
    // pacman fails.
    Step {
        name: "nu-plugins",
        tools: &["nu", "rustup"],
        after: &["pacman", "aur", "rustup"],
        requires: Some("pacman"),
        run: Run::Program("nu", &["--login", "--commands", "nu-plugins-update"]),
        ..PLAIN
    },
    Step {
        name: "pnpm",
        tools: &["pnpm", "sfw"],
        after: &["pacman"],
        run: Run::Program("sfw", &["pnpm", "update", "--global", "--latest"]),
        ..PLAIN
    },
    Step {
        name: "bun",
        tools: &["bun", "sfw"],
        after: &["pacman"],
        run: Run::Inside(bun),
        ..PLAIN
    },
    // This can replace sfw, and with it the firewall pnpm and bun run behind.
    Step {
        name: "npm",
        tools: &["npm", "sfw"],
        after: &["pacman", "pnpm", "bun"],
        run: Run::Inside(npm),
        ..PLAIN
    },
    Step {
        name: "pipx",
        tools: &["pipx"],
        after: &["pacman"],
        run: Run::Program("pipx", &["upgrade-all"]),
        ..PLAIN
    },
];

impl Step {
    pub fn missing_tools(&self) -> Vec<&'static str> {
        let path = env::var_os("PATH").unwrap_or_default();
        let missing = |tool: &&&str| !env::split_paths(&path).any(|dir| dir.join(tool).is_file());
        self.tools.iter().filter(missing).copied().collect()
    }

    pub fn command(&self) -> Result<Command> {
        let (program, args) = match self.run {
            Run::Program(program, args) => (program.into(), args),
            Run::Inside(_) => (env::current_exe()?, &["--inside", self.name][..]),
        };
        let mut command = Command::new(program);
        command.args(args);
        // npm, pnpm and bun locate global packages with these; SSH logins lack them.
        command.env("XDG_DATA_HOME", xdg("XDG_DATA_HOME", ".local/share")?);
        command.env("XDG_CACHE_HOME", xdg("XDG_CACHE_HOME", ".cache")?);
        if self.tools.contains(&"paru") {
            // INSTALLING is in English.
            command.env("LC_ALL", "C.UTF-8");
        }
        Ok(command)
    }
}

pub fn xdg(variable: &str, default: &str) -> Result<PathBuf> {
    match env::var_os(variable).filter(|value| !value.is_empty()) {
        Some(value) => Ok(value.into()),
        None => Ok(env::home_dir().context("no home directory")?.join(default)),
    }
}

/// Exit codes as a shell reports them.
pub fn exit_code(status: ExitStatus) -> i32 {
    status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or(0))
}

fn cargo() -> Result<()> {
    // The default is /tmp, which is in RAM.
    let builds = xdg("XDG_CACHE_HOME", ".cache")?.join("cargo-update");
    if builds.exists() {
        // Left by a run that was killed.
        fs::remove_dir_all(&builds)?;
    }
    fs::create_dir_all(&builds)?;
    // Ctrl+C reaches cargo too; outlive it to clean up.
    signal_hook::flag::register(
        signal_hook::consts::SIGINT,
        Arc::new(AtomicBool::new(false)),
    )?;
    let status = Command::new("cargo")
        .args(["install-update", "-agid", "--locked", "--temp-dir"])
        .arg(&builds)
        .status();
    fs::remove_dir_all(&builds)?;
    exit(exit_code(status.context("run cargo")?))
}

fn bun() -> Result<()> {
    let listed = Command::new("bun")
        .args(["pm", "ls", "--global"])
        .output()
        .context("run bun")?;
    // Bun fails when nothing was ever installed globally.
    if !listed.status.success() || String::from_utf8_lossy(&listed.stdout).contains("(0 installed)")
    {
        eprint!("{}", String::from_utf8_lossy(&listed.stderr));
        println!("Bun has no global packages.");
        return Ok(());
    }
    Err(Command::new("sfw")
        .args(["bun", "update", "--global", "--latest"])
        .exec())
    .context("run sfw")
}

fn npm() -> Result<()> {
    #[derive(serde::Deserialize)]
    struct Listed {
        #[serde(default)]
        dependencies: BTreeMap<String, serde::de::IgnoredAny>,
        #[serde(default)]
        error: serde_json::Value,
    }

    let listed = Command::new("npm")
        .args(["ls", "--global", "--depth=0", "--json"])
        .output()
        .context("run npm")?;
    // Without global packages their directory can be missing, as with npm from Nix.
    let packages = serde_json::from_slice::<Listed>(&listed.stdout)
        .ok()
        .filter(|listed| listed.error.is_null() || listed.error["code"] == "ENOENT");
    let Some(packages) = packages else {
        bail!(
            "npm could not list its packages: {}",
            String::from_utf8_lossy(&listed.stderr)
        );
    };
    let packages: Vec<_> = packages
        .dependencies
        .into_keys()
        .filter(|name| name != "sleev")
        .collect();
    if packages.is_empty() {
        println!("npm has no global packages.");
        return Ok(());
    }
    Err(Command::new("sfw")
        .args(["npm", "update", "--global"])
        .args(packages)
        .exec())
    .context("run sfw")
}
