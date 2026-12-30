mod adb;
mod agent_tools;
mod app_release;
mod arch_eac_repo;
mod arch_maintenance;
mod attention;
mod backup;
mod blood_hex;
mod bluetooth_volume;
mod boot_keys;
mod browser;
mod browser_secret;
mod claude_hook;
mod cliproxy;
mod codex_plugin;
mod deploy_plan;
mod disk_mail;
mod failure_alert;
mod fan_control;
mod hardware;
mod hermes;
mod hex_model;
mod hex_settings;
mod keyboard_battery;
mod maintenance;
mod mcp;
mod memory;
mod migration_backups;
mod monitoring;
mod nasa_wallpaper;
mod opencode;
mod pear_settings;
mod portable_settings;
mod predator_boot;
mod predator_upgrade;
mod retire_images;
mod salvage;
mod settings_merge;
mod setup;
mod sweep;
mod t3_always_on;
mod t3_cleanup;
mod t3_settings;
#[cfg(test)]
mod test_support;
#[cfg(test)]
mod tests;
mod theme;
mod tree_scan;
mod uki;
mod update_blood_hex;
mod update_immich;
mod util;
mod worktree_prune;
mod zfs_capacity;

use anyhow::Result;
use clap::{Parser, Subcommand};
use std::path::PathBuf;

#[derive(Parser)]
#[command(about = "Recurring host services and maintenance")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Choose native provider logins or Predator’s shared CLIProxy.
    #[command(
        after_help = "Defaults to status. Reopen clients after switching. Local uses each client’s own login."
    )]
    Cliproxy {
        #[command(subcommand)]
        action: Option<cliproxy::gateway::Action>,
    },
    /// Plan a deploy (docs/deploy.md): which hosts need which steps, and what
    /// blocks syncing them. Read-only.
    DeployPlan {
        /// The dotfiles checkout to evaluate.
        #[arg(long, default_value_os_t = deploy_plan::default_flake())]
        flake: PathBuf,
    },
    /// Reconnect a paired Android phone using its advertised wireless-debugging port.
    AdbWatch {
        #[arg(long, default_value = "adb")]
        adb: String,
        /// Android ro.serialno values, without the changing mDNS suffix; repeat for each phone.
        #[arg(long, required = true, value_name = "SERIAL")]
        serial: Vec<String>,
        /// Run one discovery/connection attempt, then exit.
        #[arg(long)]
        once: bool,
        /// Turn Wireless debugging off once no workstation has used the phone for
        /// this many minutes, at most a week.
        #[arg(long, value_parser = clap::value_parser!(u64).range(1..=7 * 24 * 60))]
        idle_minutes: Option<u64>,
    },
    /// Show what the ADB watcher last saw: each phone's connection, the use it
    /// counted and how long Wireless debugging stays on.
    AdbStatus {
        /// Report only these phones.
        #[arg(long, value_name = "SERIAL")]
        serial: Vec<String>,
        #[arg(long)]
        json: bool,
    },
    FanControl {
        #[command(subcommand)]
        action: fan_control::Operation,
    },
    /// Start an MCP process with one file-backed credential in its environment.
    McpWithCredential {
        file: PathBuf,
        variable: String,
        #[arg(required = true, num_args = 1.., trailing_var_arg = true)]
        command: Vec<std::ffi::OsString>,
    },
    /// Call a status tool on each MCP server in a JSON list and fail when any
    /// session is unusable.
    McpHealth {
        config: PathBuf,
    },
    ClaudeBrowserHook {
        browser_mcp: PathBuf,
    },
    /// Print the content hash Codex records when trusting a plugin's hooks.
    CodexPluginHash {
        root: PathBuf,
    },
    T3Settings {
        #[arg(long, global = true)]
        base_dir: Option<PathBuf>,
        #[command(subcommand)]
        action: t3_settings::Operation,
    },
    /// Show whether T3 counts main and laptop as always on, or reset both.
    ///
    /// T3 decides from recorded uptime: always on is 22 hours up on two of the
    /// last three days. Clients expect other machines to be offline at times
    /// and load balancing picks them last.
    T3AlwaysOn {
        /// Forget the recorded uptime, so T3 decides again in two to three days.
        /// Until then clients treat both machines as always on, but neither
        /// downloads T3 updates in the background. Clients that are already
        /// connected keep the old verdict until they reconnect.
        #[arg(long)]
        reset: bool,
    },
    /// Capture or merge Hex's portable preferences without copying private state.
    HexSettings {
        #[command(subcommand)]
        action: portable_settings::Operation,
    },
    /// Capture or merge Blood Hex's shared settings.
    BloodHexSettings {
        /// The app, which converts Hex's preferences to its own.
        #[arg(long)]
        executable: PathBuf,
        #[command(subcommand)]
        action: blood_hex::Operation,
    },
    /// Capture or merge Pear Desktop's portable preferences without window state or credentials.
    PearSettings {
        #[command(subcommand)]
        action: portable_settings::Operation,
    },
    /// Git merge driver for the settings bundles that Chezmoi tracks.
    MergeSettings {
        base: PathBuf,
        ours: PathBuf,
        theirs: PathBuf,
    },
    /// Install the selected Hex model; exit unsuccessfully until it is ready.
    HexModel {
        #[arg(long)]
        hex: String,
    },
    BootstrapAgentTools {
        package: PathBuf,
    },
    AgentToolsBackups {
        #[command(subcommand)]
        action: migration_backups::Operation,
    },
    AgentToolsEnvironment {
        file: PathBuf,
    },
    AgentToolsT3Opencode,
    /// Refresh the local repository for the official signed CachyOS EAC kernel.
    ArchEacRepo {
        config: PathBuf,
        keyring: PathBuf,
        repository: PathBuf,
    },
    ArchUki {
        config: PathBuf,
    },
    PredatorBoot {
        #[arg(long)]
        config: PathBuf,
        #[command(subcommand)]
        action: predator_boot::Operation,
    },
    /// Wait for Predator's unattended build window and an idle host.
    PredatorUpgradeReady {
        user: String,
    },
    /// Build and activate Predator's nightly NixOS, Hermes and Immich update.
    PredatorUpgrade {
        flake: String,
        user: String,
    },
    /// List or remove obsolete Podman digests replaced by these deployed pins.
    RetireImages {
        #[arg(long)]
        apply: bool,
        #[arg(required = true)]
        pins: Vec<String>,
    },
    BrowserControl {
        #[arg(long)]
        config: PathBuf,
    },
    /// Exercise a disposable Camofox instance inside the isolated systemd unit.
    CamofoxLaunchCheck {
        config: PathBuf,
        server: PathBuf,
        cache: PathBuf,
    },
    /// Fill a browser field from a command's stdout without exposing the value.
    BrowserSecret(browser_secret::Options),
    HermesConfigure {
        #[arg(long)]
        config: PathBuf,
        #[arg(long)]
        defaults: PathBuf,
    },
    Hermes {
        #[command(subcommand)]
        action: hermes::Operation,
    },
    StorageAlerts {
        #[arg(long)]
        test: bool,
    },
    HardwareAlerts {
        #[arg(long)]
        test: bool,
    },
    BeszelSetup {
        password_file: PathBuf,
        smtp_token_file: PathBuf,
        recipient: String,
    },
    /// Email why a unit failed, from its OnFailure= service.
    FailureAlert {
        key_file: PathBuf,
        recipient: String,
        unit: String,
    },
    /// Email a ZED event. ZED describes it in ZEVENT_* and pipes in a full report.
    ZedAlert {
        key_file: PathBuf,
        recipient: String,
        subject: String,
    },
    /// Email a smartd warning, which smartd describes in SMARTD_*.
    SmartAlert {
        key_file: PathBuf,
        recipient: String,
        /// Monitored disks as NAME=DEVICE.
        disks: Vec<String>,
    },
    /// Email warning/critical ZFS pool capacity alerts without pruning data.
    ZfsCapacity {
        config: PathBuf,
        #[arg(long)]
        test: bool,
    },
    Backup {
        config: PathBuf,
    },
    /// Inspect and clean up idle agent workspaces, build directories, old
    /// Trash and package cache leftovers.
    ///
    /// Run `sweep` with no subcommand to see when each item is due for
    /// cleanup or why it stays; `sweep status` is the same listing, and
    /// `--only` narrows it to some categories. `sweep` is the installed name
    /// for `host-tools sweep`.
    ///
    /// Hourly cleanup removes managed workspaces after 3 idle days:
    /// ~/dev/scratch task folders, T3 scratch and worktrees, OpenCode
    /// worktrees, and linked Git worktrees under ~/dev, including worktrees in
    /// nested project directories. Their Cargo build directories go after 3
    /// idle days too, even in a workspace that is busy or held. On
    /// workstations it also removes Trash entries and Bun and Paru leftovers
    /// after 7 days, and unused pnpm stores and the npm cache after 30.
    ///
    /// Outside the managed roots, sweep leaves primary checkouts and ordinary
    /// directories alone. A checkout's .scratch directory is not a separate
    /// cleanup target. Workspace age alone is not enough: sweep checks active
    /// use, locks, holds, and whether it can save Git work before removal.
    ///
    /// Leave temporary artifacts in scratch unless the user asks to keep
    /// them. `sweep keep PATH` holds the containing workspace in place, except
    /// its unused build directories. It does not make a copy.
    #[command(
        verbatim_doc_comment,
        args_conflicts_with_subcommands = true,
        after_long_help = "\
Examples:
  sweep --json | from json                List everything as a Nushell table
  sweep --only builds                     List Cargo build directories only
  sweep clean --dry-run                   Preview what the hourly run removes now
  sweep clean --within 3d                 Bring forward the next 3 days of cleanup
  sweep clean --only trash --older-than 1d  Empty Trash entries older than a day
  sweep keep dev/scratch/task/out --for 2d  Hold an output for two days
  sweep wip                               Find saved work and recovery IDs
  sweep restore my-task                   Recover into ./my-task-restored"
    )]
    Sweep {
        #[command(flatten)]
        list: sweep::List,
        #[command(subcommand)]
        command: Option<sweep::Command>,
    },
    NextcloudSetup {
        config: PathBuf,
    },
    RequireMount {
        dataset: String,
        mountpoint: PathBuf,
        directory: PathBuf,
    },
    LidScreen,
    Ryzenadj {
        #[arg(long)]
        watch: bool,
    },
    /// Fetch NASA's latest APOD image and apply it to every Plasma desktop.
    NasaWallpaper,
    ThemeWatch {
        /// dconf binary to drive.
        #[arg(long, default_value = "dconf")]
        dconf: String,
    },
    /// Install the root-owned Arch maintenance files from arch/maintenance.
    ArchMaintenance {
        #[arg(long, default_value = "arch/maintenance")]
        source: PathBuf,
        /// Install only the host-tools pin and process OOM protection.
        #[arg(long)]
        oom_only: bool,
    },
    /// Restore missing audio and volume control on the Marshall speaker.
    BluetoothVolume,
    /// Print the split keyboard's battery levels as JSON, or null when disconnected.
    KeyboardBattery,
    /// Move Blood Hex and its toolchain pins to the newest published beta.
    UpdateBloodHex {
        #[arg(default_value = "pkgs/blood-hex/pins.json")]
        pins: PathBuf,
    },
    /// Bump the tracked Immich pins to the newest stable release in their major.
    UpdateImmich {
        #[arg(default_value = "modules/nixos/immich/images.json")]
        pins: PathBuf,
        /// Preview the more conservative unattended update, without writing files.
        #[arg(long)]
        nightly_preview: bool,
    },
    OomProtect {
        #[arg(long)]
        user: String,
    },
    BtrfsSpaceCheck {
        #[arg(long)]
        notify: bool,
        #[arg(default_value = "/")]
        path: PathBuf,
    },
    /// Notify once when disk or Btrfs allocation space crosses a warning threshold.
    DiskAlerts {
        #[arg(default_value = "/")]
        path: PathBuf,
        #[arg(long)]
        test: bool,
    },
    Wol {
        #[arg(long, default_value = "98:29:a6:3a:a7:50")]
        mac: String,
        #[arg(long, default_value = "192.168.1.255:9")]
        destination: String,
    },
}

fn run() -> Result<()> {
    match Cli::parse().command {
        Commands::AdbWatch {
            adb,
            serial,
            once,
            idle_minutes,
        } => adb::run(
            &adb,
            &serial,
            once,
            idle_minutes.map(|minutes| std::time::Duration::from_secs(minutes * 60)),
        ),
        Commands::AdbStatus { serial, json } => adb::status(&serial, json),
        Commands::DeployPlan { flake } => deploy_plan::run(&flake),
        Commands::Cliproxy { action } => cliproxy::gateway::run(action.unwrap_or_default()),
        Commands::FanControl { action } => fan_control::run(action),
        Commands::McpWithCredential {
            file,
            variable,
            command,
        } => mcp::with_credential(&file, &variable, &command),
        Commands::McpHealth { config } => mcp::health(&config),
        Commands::ClaudeBrowserHook { browser_mcp } => claude_hook::run(&browser_mcp),
        Commands::CodexPluginHash { root } => codex_plugin::run(&root),
        Commands::T3Settings { base_dir, action } => t3_settings::run(base_dir, action),
        Commands::T3AlwaysOn { reset } => t3_always_on::run(reset),
        Commands::MergeSettings { base, ours, theirs } => {
            settings_merge::git_driver(&base, &ours, &theirs)
        }
        Commands::HexSettings { action } => hex_settings::run(action),
        Commands::BloodHexSettings { executable, action } => blood_hex::run(&executable, action),
        Commands::PearSettings { action } => pear_settings::run(action),
        Commands::HexModel { hex } => hex_model::run(&hex),
        Commands::BootstrapAgentTools { package } => agent_tools::bootstrap(&package),
        Commands::AgentToolsBackups { action } => migration_backups::run(action),
        Commands::AgentToolsEnvironment { file } => agent_tools::environment(&file),
        Commands::AgentToolsT3Opencode => agent_tools::t3_opencode(),
        Commands::ArchEacRepo {
            config,
            keyring,
            repository,
        } => arch_eac_repo::run(&config, &keyring, &repository),
        Commands::ArchUki { config } => uki::run(&config),
        Commands::PredatorBoot { config, action } => predator_boot::run(&config, action),
        Commands::PredatorUpgradeReady { user } => {
            // The unit's ExecCondition skips the run on 1 and fails it on 255.
            let code = match predator_upgrade::ready(&user) {
                Ok(true) => return Ok(()),
                Ok(false) => 1,
                Err(error) => {
                    eprintln!("host-tools: {error:#}");
                    255
                }
            };
            std::process::exit(code)
        }
        Commands::PredatorUpgrade { flake, user } => predator_upgrade::upgrade(&flake, &user),
        Commands::RetireImages { apply, pins } => retire_images::run(&pins, apply),
        Commands::BrowserControl { config } => browser::run(&config),
        Commands::CamofoxLaunchCheck {
            config,
            server,
            cache,
        } => browser::check_launch(&config, &server, &cache),
        Commands::BrowserSecret(options) => browser_secret::run(options),
        Commands::Hermes { action } => hermes::operations(action),
        Commands::HermesConfigure { config, defaults } => hermes::configure(&config, &defaults),
        Commands::StorageAlerts { test } => monitoring::alerts(test),
        Commands::HardwareAlerts { test } => {
            if test {
                monitoring::hardware_alert_test()
            } else {
                monitoring::hardware_alerts()
            }
        }
        Commands::BeszelSetup {
            password_file,
            smtp_token_file,
            recipient,
        } => setup::beszel(&password_file, &smtp_token_file, &recipient),
        Commands::FailureAlert {
            key_file,
            recipient,
            unit,
        } => failure_alert::run(&key_file, &recipient, &unit),
        Commands::ZedAlert {
            key_file,
            recipient,
            subject,
        } => disk_mail::zed(&key_file, &recipient, &subject),
        Commands::SmartAlert {
            key_file,
            recipient,
            disks,
        } => disk_mail::smart(&key_file, &recipient, &disks),
        Commands::ZfsCapacity { config, test } => zfs_capacity::run(&config, test),
        Commands::Backup { config } => backup::run(&config),
        Commands::Sweep { list, command } => sweep::run(command, list),
        Commands::NextcloudSetup { config } => setup::nextcloud(&config),
        Commands::RequireMount {
            dataset,
            mountpoint,
            directory,
        } => {
            util::run(
                "findmnt",
                &[
                    "--source",
                    &dataset,
                    "--mountpoint",
                    util::path(&mountpoint)?,
                ],
            )?;
            std::fs::create_dir_all(directory)?;
            Ok(())
        }
        Commands::LidScreen => hardware::lid(),
        Commands::Ryzenadj { watch } => hardware::ryzenadj(watch),
        Commands::NasaWallpaper => nasa_wallpaper::run(),
        Commands::ThemeWatch { dconf } => theme::run(&dconf),
        Commands::ArchMaintenance { source, oom_only } => {
            arch_maintenance::apply(&source, oom_only)
        }
        Commands::BluetoothVolume => bluetooth_volume::run(),
        Commands::KeyboardBattery => keyboard_battery::run(),
        Commands::UpdateBloodHex { pins } => update_blood_hex::run(&pins),
        Commands::UpdateImmich {
            pins,
            nightly_preview,
        } => update_immich::run(&pins, nightly_preview),
        Commands::OomProtect { user } => memory::run(&user),
        Commands::BtrfsSpaceCheck { notify, path } => maintenance::btrfs(&path, notify),
        Commands::DiskAlerts { path, test } => maintenance::disk_alerts(&path, test),
        Commands::Wol { mac, destination } => hardware::wol(&mac, &destination),
    }
}

fn main() {
    if let Err(error) = run() {
        eprintln!("host-tools: {error:#}");
        std::process::exit(1);
    }
}

#[cfg(test)]
#[test]
fn hermes_lifecycle_cli_requires_archive_only_for_restore() {
    assert!(Cli::try_parse_from(["host-tools", "hermes", "restore"]).is_err());
    assert!(Cli::try_parse_from(["host-tools", "hermes", "unknown"]).is_err());
    assert!(
        Cli::try_parse_from([
            "host-tools",
            "hermes",
            "status",
            "--archive",
            "backup.tar.gz"
        ])
        .is_err()
    );
    let parsed = Cli::try_parse_from([
        "host-tools",
        "hermes",
        "restore",
        "--archive",
        "backup.tar.gz",
    ])
    .unwrap();
    assert!(
        matches!(parsed.command, Commands::Hermes { action: hermes::Operation::Restore { archive } } if archive == *"backup.tar.gz")
    );
}
