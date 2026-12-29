//! Public credential companions carry phase signatures without changing initrd.
use crate::{app_release::HermesRelease, boot_keys::PublicKey, util};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use clap::Subcommand;
use object::{Architecture, Object, ObjectSection, read::pe::PeFile64};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fs, io,
    path::{Component, Path, PathBuf},
    process::Command,
    time::{Duration, SystemTime},
};
use tempfile::{NamedTempFile, TempDir};

const STATE: &str = "/var/lib/predator-boot";
const PROFILES: &str = "/nix/var/nix/profiles";
const CHECKPOINT_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const INSTALL_GENERATION_LIMIT: usize = 5;
const PROFILE_ROLLBACK_RECEIPT: &str = "PREDATOR_PROFILE_ROLLBACK_RECEIPT";
const LOADER_ONESHOT: &str =
    "/sys/firmware/efi/efivars/LoaderEntryOneShot-4a67b082-0a4c-41cf-b6c7-440b29bb8c4f";
const LOADER_IMAGES: [&str; 2] = ["EFI/BOOT/BOOTX64.EFI", "EFI/systemd/systemd-bootx64.efi"];
const MARKER: &str = "predator.authenticated-boot=1";
const SIGNATURE: &str = "/run/credentials/@encrypted/predator-pcr-signature";
const CREDENTIAL: &str = "predator-pcr-signature.cred";
const MEASURED: &[&str] = &[
    ".linux", ".osrel", ".cmdline", ".initrd", ".ucode", ".splash", ".dtb", ".uname", ".sbat",
    ".pcrpkey",
];
const UNSUPPORTED: &[&str] = &[".dtbauto", ".hwids", ".profile", ".efifw"];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    esp: PathBuf,
    certificate: PathBuf,
    token_directory: PathBuf,
    installer: PathBuf,
    recovery_identity: RecoveryIdentity,
    disks: Disks,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Disks {
    backup1: PathBuf,
    backup3: PathBuf,
    backup4: PathBuf,
    fast: PathBuf,
    root: PathBuf,
    tank1: PathBuf,
    tank2: PathBuf,
    tank3: PathBuf,
    tank4: PathBuf,
}

impl Disks {
    fn devices(&self) -> [(&'static str, &Path); 9] {
        [
            ("backup1", &self.backup1),
            ("backup3", &self.backup3),
            ("backup4", &self.backup4),
            ("fast", &self.fast),
            ("root", &self.root),
            ("tank1", &self.tank1),
            ("tank2", &self.tank2),
            ("tank3", &self.tank3),
            ("tank4", &self.tank4),
        ]
    }
}

#[derive(Deserialize)]
#[serde(transparent)]
struct RecoveryIdentity(PathBuf);

#[derive(Clone, Copy)]
enum Authority {
    Root,
    Data,
}

impl Authority {
    const ALL: [Self; 2] = [Self::Root, Self::Data];

    fn name(self) -> &'static str {
        match self {
            Self::Root => "root",
            Self::Data => "data",
        }
    }

    fn phase(self) -> &'static str {
        match self {
            Self::Root => "enter-initrd",
            Self::Data => "enter-initrd:leave-initrd",
        }
    }

    fn key(self, suffix: &str) -> PathBuf {
        Path::new(STATE).join(format!("{}-{suffix}.pem", self.name()))
    }
}

fn public_keys() -> Result<[PublicKey; 2]> {
    let root = PublicKey::read(&Authority::Root.key("public"))?;
    let data = PublicKey::read(&Authority::Data.key("public"))?;
    ensure!(root != data, "root/data signing authorities must differ");
    Ok([root, data])
}

fn signing_keys() -> Result<[PublicKey; 2]> {
    let keys = public_keys()?;
    for (authority, key) in Authority::ALL.into_iter().zip(&keys) {
        key.validate_private(&authority.key("private"))?;
    }
    Ok(keys)
}

#[derive(Subcommand)]
pub enum Operation {
    Install,
    Switch { system: PathBuf },
    PruneGenerations,
    Audit,
}

pub fn run(configuration: &Path, action: Operation) -> Result<()> {
    ensure!(unsafe { libc::geteuid() } == 0, "requires root");
    ensure!(
        util::read("/etc/hostname")?.trim() == "predator",
        "requires Predator"
    );
    if let Operation::Switch { system } = action {
        return match switch(&system)? {
            SwitchOutcome::Activated => Ok(()),
            SwitchOutcome::RebootRequired => std::process::exit(100),
        };
    }
    unsafe { libc::umask(0o077) };
    let config: Config = serde_json::from_slice(&fs::read(configuration)?)?;
    ensure!(
        config
            .disks
            .devices()
            .iter()
            .all(|(_, p)| p.parent() == Some(Path::new("/dev/disk/by-id"))),
        "disks must use persistent device identities"
    );
    match action {
        Operation::Audit => audit(&config),
        Operation::Install => {
            let _boot = lock("install.lock")?;
            let mut esp_changed = false;
            let result = install(&config, &mut esp_changed);
            if let Err(error) = &result
                && !esp_changed
                && let Some(receipt) = std::env::var_os(PROFILE_ROLLBACK_RECEIPT)
            {
                fs::write(receipt, []).with_context(|| {
                    format!("boot installation failed: {error:#}; authorize profile restoration")
                })?;
            }
            result
        }
        Operation::PruneGenerations => {
            let activation = lock_file("activation.lock")?;
            match activation.try_lock() {
                Ok(()) => {}
                Err(fs::TryLockError::WouldBlock) => {
                    println!("Keeping all generations while an activation is in progress");
                    return Ok(());
                }
                Err(error) => return Err(error).context("lock Predator activation"),
            }
            let _boot = lock("install.lock")?;
            prune_generations(&config)
        }
        Operation::Switch { .. } => unreachable!(),
    }
}

fn lock_file(name: &str) -> Result<fs::File> {
    Ok(fs::File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(Path::new(STATE).join(name))?)
}

fn lock(name: &str) -> Result<fs::File> {
    let file = lock_file(name)?;
    file.lock().with_context(|| format!("acquire {name}"))?;
    Ok(file)
}

pub enum SwitchOutcome {
    Activated,
    RebootRequired,
}

pub fn switch(system: &Path) -> Result<SwitchOutcome> {
    let _activation = lock("activation.lock")?;
    let system = system.canonicalize()?;
    let activate = system.join("bin/switch-to-configuration");
    ensure!(
        system.parent() == Some(Path::new("/nix/store")) && activate.is_file(),
        "expected a built NixOS system closure"
    );
    let profile = system_profile();
    let previous_link = fs::read_link(&profile)?;
    let previous =
        profile_number(util::path(&previous_link)?).context("unexpected system profile link")?;
    let running_before = fs::canonicalize("/run/current-system")?;
    // A workstation checkout can predate unattended application updates.
    // Refuse the stale closure before changing the profile or stopping services.
    HermesRelease::deployed(&running_before)?
        .check_successor(&HermesRelease::deployed(&system)?)?;
    let running_images = crate::update_immich::Pins::deployed(&running_before)?;
    running_images.check_successor(&crate::update_immich::Pins::deployed(&system)?)?;
    let transaction = tempfile::tempdir_in(STATE)?;
    let receipt = transaction.path().join("restore-profile");
    let profile_path = util::path(&profile)?;
    util::run(
        "nix-env",
        &["--profile", profile_path, "--set", util::path(&system)?],
    )?;
    let attempted_link = fs::read_link(&profile)?;
    let status = Command::new(&activate)
        .arg("switch")
        .env(PROFILE_ROLLBACK_RECEIPT, &receipt)
        .status()
        .with_context(|| format!("run {}", activate.display()))?;
    if status.success() {
        return Ok(SwitchOutcome::Activated);
    }
    if status.code() == Some(100) {
        return Ok(SwitchOutcome::RebootRequired);
    }
    // Only the boot hook can confirm that publication never started or was
    // rolled back. An older hook, or an activation failure after the hook
    // succeeds, must leave the profile in place for boot or recovery.
    if fs::exists(receipt)?
        && attempted_link != previous_link
        && Path::new("/run/current-system")
            .canonicalize()
            .is_ok_and(|running| running == running_before)
        && fs::read_link(&profile).is_ok_and(|selected| selected == attempted_link)
        && profile
            .canonicalize()
            .is_ok_and(|selected| selected == system)
    {
        util::run(
            "nix-env",
            &[
                "--profile",
                profile_path,
                "--switch-generation",
                &previous.to_string(),
            ],
        )
        .with_context(|| format!("activation failed ({status}); restoring the system profile"))?;
    }
    anyhow::bail!("{} switch failed ({status})", activate.display())
}

#[derive(PartialEq, Eq)]
struct SystemGeneration {
    system: PathBuf,
    created: SystemTime,
}

#[derive(Debug, PartialEq, Eq)]
struct GenerationRetention {
    boot_entries: BTreeSet<u32>,
    aging: Option<u32>,
}

fn profile_number(name: &str) -> Option<u32> {
    let digits = name.strip_prefix("system-")?.strip_suffix("-link")?;
    let number: u32 = digits.parse().ok()?;
    (digits == number.to_string()).then_some(number)
}

fn retained_generations(
    generations: &BTreeMap<u32, SystemGeneration>,
    current: u32,
    booted: &Path,
    now: SystemTime,
) -> Result<Option<GenerationRetention>> {
    let active = &generations
        .get(&current)
        .context("missing system profile generation")?
        .system;
    let known_good = booted_generation(generations, current, booted)?;
    let distinct = generations
        .iter()
        .filter(|(_, generation)| generation.system != *active && generation.system != booted);
    let cutoff = now
        .checked_sub(CHECKPOINT_AGE)
        .context("checkpoint cutoff")?;
    let checkpoint = distinct
        .clone()
        .filter(|(_, generation)| generation.created <= cutoff)
        .max_by_key(|(number, generation)| (generation.created, **number));
    let Some((&checkpoint, saved)) = checkpoint else {
        return Ok(None);
    };
    // Keep one younger closure long enough to replace the checkpoint. Choosing
    // the oldest eligible candidate lets it mature even during daily upgrades.
    let candidate = distinct
        .clone()
        .filter(|(_, generation)| generation.system != saved.system && generation.created > cutoff)
        .min_by_key(|(number, generation)| (generation.created, **number))
        .map(|(&number, _)| number);
    let mut boot_entries = BTreeSet::from([current, known_good, checkpoint]);
    let aging = if current == known_good {
        let spare = candidate.or_else(|| {
            distinct
                .rev()
                .find(|(_, generation)| generation.system != saved.system)
                .map(|(&number, _)| number)
        });
        boot_entries.extend(spare);
        None
    } else {
        candidate
    };
    Ok(Some(GenerationRetention {
        boot_entries,
        aging,
    }))
}

fn booted_generation(
    generations: &BTreeMap<u32, SystemGeneration>,
    current: u32,
    booted: &Path,
) -> Result<u32> {
    if generations
        .get(&current)
        .is_some_and(|entry| entry.system == booted)
    {
        return Ok(current);
    }
    generations
        .iter()
        .rev()
        .find_map(|(&number, generation)| (generation.system == booted).then_some(number))
        .context("the booted system has no profile generation")
}

fn install_generations(
    profile: &SystemProfile,
    booted: &Path,
    default: u32,
    now: SystemTime,
) -> Result<BTreeSet<u32>> {
    let mut selected =
        match retained_generations(&profile.generations, profile.current, booted, now)? {
            Some(retention) => retention.boot_entries,
            None => {
                let active = &profile.generations[&profile.current].system;
                let mut selected = BTreeSet::from([
                    profile.current,
                    booted_generation(&profile.generations, profile.current, booted)?,
                ]);
                selected.extend(
                    profile
                        .generations
                        .iter()
                        .filter(|(_, entry)| entry.system != *active && entry.system != booted)
                        .min_by_key(|(number, entry)| (entry.created, **number))
                        .map(|(&number, _)| number),
                );
                selected
            }
        };
    selected.insert(default);
    for &number in profile.generations.keys().rev() {
        if selected.len() == INSTALL_GENERATION_LIMIT {
            break;
        }
        selected.insert(number);
    }
    Ok(selected)
}

fn system_profile() -> PathBuf {
    Path::new(PROFILES).join("system")
}

#[derive(PartialEq, Eq)]
struct SystemProfile {
    current: u32,
    generations: BTreeMap<u32, SystemGeneration>,
}

impl SystemProfile {
    fn read() -> Result<Self> {
        let selected = fs::read_link(system_profile())?;
        let current =
            profile_number(util::path(&selected)?).context("unexpected system profile link")?;
        let mut generations = BTreeMap::new();
        for entry in fs::read_dir(PROFILES)? {
            let entry = entry?;
            if let Some(number) = entry.file_name().to_str().and_then(profile_number) {
                let link = entry.path();
                let metadata = fs::symlink_metadata(&link)?;
                ensure!(
                    metadata.is_symlink(),
                    "not a generation link: {}",
                    link.display()
                );
                generations.insert(
                    number,
                    SystemGeneration {
                        system: fs::canonicalize(&link)?,
                        created: metadata.modified()?,
                    },
                );
            }
        }
        Ok(Self {
            current,
            generations,
        })
    }

    fn check_unchanged(&self) -> Result<()> {
        ensure!(
            Self::read()? == *self,
            "system profile changed during generation pruning"
        );
        Ok(())
    }

    fn systems(&self, numbers: BTreeSet<u32>) -> Result<BTreeMap<u32, &Path>> {
        numbers
            .into_iter()
            .map(|number| {
                let generation = self
                    .generations
                    .get(&number)
                    .with_context(|| format!("retained generation {number} has no profile link"))?;
                Ok((number, generation.system.as_path()))
            })
            .collect()
    }
}

fn prune_generations(config: &Config) -> Result<()> {
    let profile = SystemProfile::read()?;
    let booted = fs::canonicalize("/run/booted-system")?;
    if fs::canonicalize("/run/current-system")? != fs::canonicalize(system_profile())? {
        println!("Keeping all generations while the running system differs from the profile");
        return Ok(());
    }
    let Some(GenerationRetention {
        mut boot_entries,
        aging,
    }) = retained_generations(
        &profile.generations,
        profile.current,
        &booted,
        SystemTime::now(),
    )?
    else {
        println!("Keeping all generations until a separate seven-day checkpoint is available");
        return Ok(());
    };
    if fs::exists(LOADER_ONESHOT)? {
        println!("Keeping all generations while a one-shot boot entry is armed");
        return Ok(());
    }

    let entries = boot_entries_on(&config.esp, false)?;
    let default = prune_default(&entries, &config.esp)?;
    let default_path = default
        .path
        .as_deref()
        .context("missing default boot image")?;
    let default_number = image_generation(default_path).context("not a NixOS default image")?;
    if boot_entries.insert(default_number) {
        println!("Keeping pinned boot default generation {default_number} as well");
    }
    let retained = profile.systems(boot_entries)?;
    let remove: Vec<_> = profile
        .generations
        .keys()
        .filter(|number| !retained.contains_key(number) && aging != Some(**number))
        .map(u32::to_string)
        .collect();
    let work = Path::new(STATE).join("prune-staging");
    clear_staging_directory(&work)?;
    fs::create_dir(&work)?;
    let result = stage_prune(config, &profile, &retained, &work, default);
    let cleanup = clear_staging_directory(&work);
    result?;
    cleanup?;

    println!("Keeping signed Predator generations {:?}", retained.keys());
    if let Some(number) = aging.filter(|n| !retained.contains_key(n)) {
        println!("Keeping generation {number} in the profile as the next checkpoint");
    }
    if remove.is_empty() {
        return Ok(());
    }
    profile.check_unchanged()?;
    let path = system_profile();
    let mut args = vec!["--profile", util::path(&path)?, "--delete-generations"];
    args.extend(remove.iter().map(String::as_str));
    util::run("nix-env", &args)
}

fn stage_generations(
    config: &Config,
    keys: &[PublicKey; 2],
    retained: &BTreeMap<u32, &Path>,
    work: &Path,
    previous: &BTreeSet<PathBuf>,
) -> Result<BTreeMap<PathBuf, PathBuf>> {
    let stage = work.join("esp");
    let links = work.join("profiles");
    fs::create_dir_all(&stage)?;
    fs::create_dir(&links)?;
    // Lanzaboote compares against the installed loaders before replacing them.
    for path in LOADER_IMAGES {
        let installed = config.esp.join(path);
        if fs::exists(&installed)? {
            copy_file(&installed, &stage.join(path))?;
        }
    }
    // Let Lanzaboote reuse the installed image identities and payloads. Its
    // garbage collector can only see this private copy.
    for path in previous {
        let keep = if managed_image(path) {
            let number = image_profile_number(path).context("unrecognized NixOS image on ESP")?;
            retained.contains_key(&number)
        } else {
            true
        };
        if keep {
            copy_file(path, &stage.join(path.strip_prefix(&config.esp)?))?;
        }
    }
    let mut args = vec![util::path(&stage)?.to_owned()];
    for (number, system) in retained {
        let link = links.join(format!("system-{number}-link"));
        std::os::unix::fs::symlink(system, &link)?;
        args.push(util::path(&link)?.to_owned());
    }
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    util::run(util::path(&config.installer)?, &args)?;
    sign_esp(config, keys, &stage, retained)?;

    boot_artifacts(&stage)?
        .into_iter()
        .map(|source| {
            let target = config.esp.join(source.strip_prefix(&stage)?);
            Ok((target, source))
        })
        .collect()
}

fn stage_prune(
    config: &Config,
    profile: &SystemProfile,
    retained: &BTreeMap<u32, &Path>,
    work: &Path,
    default: &BootEntry,
) -> Result<()> {
    let previous = boot_artifacts(&config.esp)?;
    let staged = stage_generations(config, &signing_keys()?, retained, work, &previous)?;
    let default_path = default
        .path
        .as_deref()
        .context("missing default boot image")?;
    ensure!(
        staged.contains_key(default_path),
        "staged set would replace the current boot default"
    );
    // Test the effective default with both the union and the final set. In
    // either state the exact current default must still win loader selection.
    // The preview has the live loader settings and EFI variables.
    let preview = work.join("preview");
    copy_file(
        &config.esp.join("loader/loader.conf"),
        &preview.join("loader/loader.conf"),
    )?;
    for entry in managed_files(&config.esp.join("loader/entries"), |path| {
        path.extension().is_some_and(|ext| ext == "conf")
    })? {
        copy_file(&entry, &preview.join(entry.strip_prefix(&config.esp)?))?;
    }
    let images = preview.join("EFI/Linux");
    fs::create_dir_all(&images)?;
    for path in managed_files(&config.esp.join("EFI/Linux"), |path| {
        path.extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("efi"))
    })? {
        let target = images.join(path.file_name().context("boot image filename")?);
        if let Some(source) = staged.get(&path) {
            fs::hard_link(source, target)?;
        } else {
            copy_file(&path, &target)?;
        }
    }
    for (target, source) in &staged {
        if managed_image(target) && !previous.contains(target) {
            fs::hard_link(
                source,
                images.join(target.file_name().context("boot image filename")?),
            )?;
        }
    }
    check_boot_selection(&preview, default, true)?;
    for image in previous
        .iter()
        .filter(|path| managed_image(path) && !staged.contains_key(*path))
    {
        fs::remove_file(preview.join(image.strip_prefix(&config.esp)?))?;
    }
    check_boot_selection(&preview, default, true)?;
    profile.check_unchanged()?;
    check_boot_selection(&config.esp, default, false)?;
    publish_generations(&config.esp, &staged)?;
    profile.check_unchanged()?;
    check_boot_selection(&config.esp, default, false)?;
    retire_generations(&config.esp, &staged, &previous)
}

fn check_boot_selection(esp: &Path, default: &BootEntry, preview: bool) -> Result<()> {
    ensure!(
        !fs::exists(LOADER_ONESHOT)?
            && prune_default(&boot_entries_on(esp, preview)?, esp)?.id == default.id,
        "generation pruning would change the boot default"
    );
    Ok(())
}

fn prune_default<'a>(entries: &'a [BootEntry], esp: &Path) -> Result<&'a BootEntry> {
    entries
        .iter()
        .find(|entry| {
            entry.is_default
                && entry.path.as_deref().is_some_and(|path| {
                    path.starts_with(esp.join("EFI/Linux")) && image_generation(path).is_some()
                })
        })
        .context("cannot identify the installed Predator boot default")
}

impl RecoveryIdentity {
    fn credential(&self) -> PathBuf {
        self.0.join("host-key.cred")
    }

    fn prepare(&self, authority: &PublicKey) -> Result<()> {
        let directory = &self.0;
        if !fs::exists(directory)? {
            ensure!(
                util::read("/proc/cmdline")?
                    .split_whitespace()
                    .any(|v| v == MARKER),
                "provision recovery identity from an authenticated normal boot"
            );
            BootPhases::current()?.require_separator()?;
            let work = tempfile::tempdir_in(directory.parent().context("recovery state parent")?)?;
            let private = work.path().join("host-key");
            util::run(
                "ssh-keygen",
                &["-q", "-t", "ed25519", "-N", "", "-f", util::path(&private)?],
            )?;
            let encrypted = work.path().join("host-key.cred");
            util::run(
                "systemd-creds",
                &[
                    "encrypt",
                    "--with-key=tpm2-with-public-key",
                    "--tpm2-device=/dev/tpmrm0",
                    "--tpm2-pcrs=7",
                    "--tpm2-public-key-pcrs=11",
                    &format!(
                        "--tpm2-public-key={}",
                        Authority::Root.key("public").display()
                    ),
                    "--name=predator-recovery-ssh",
                    "--refuse-null",
                    util::path(&private)?,
                    util::path(&encrypted)?,
                ],
            )?;
            fs::write(work.path().join("root-authority"), authority.fingerprint())?;
            fs::rename(work.path(), directory).context("publish complete recovery identity")?;
        }
        ensure!(
            fs::read_to_string(directory.join("root-authority"))? == authority.fingerprint(),
            "recovery credential uses a different signing authority; restore its matching backup"
        );
        ensure!(
            fs::metadata(self.credential())?.len() > 0,
            "empty recovery credential"
        );
        let public = fs::read_to_string(directory.join("host-key.pub"))?;
        let derived = util::output(
            "ssh-keygen",
            &["-y", "-f", util::path(&directory.join("host-key"))?],
        )?;
        ensure!(
            public
                .split_whitespace()
                .take(2)
                .eq(derived.split_whitespace().take(2)),
            "mismatched recovery SSH identity"
        );
        println!("Recovery SSH identity: {}", public.trim());
        Ok(())
    }

    fn audit(&self) -> Result<()> {
        let public = self.0.join("host-key.pub");
        let fingerprint =
            util::output("ssh-keygen", &["-lf", util::path(&public)?, "-E", "sha256"])?;
        let fingerprint = fingerprint
            .split_whitespace()
            .nth(1)
            .context("SSH fingerprint")?;
        ensure!(
            recovery_key_proof(&boot_log("predator-recovery-key.service")?, fingerprint),
            "no proof that initrd unsealed the pinned recovery identity"
        );
        let plaintext = NamedTempFile::new_in("/run")?;
        let late = Command::new("systemd-creds")
            .env("SYSTEMD_LOG_LEVEL", "debug")
            .args([
                "decrypt",
                "--name=predator-recovery-ssh",
                "--refuse-null",
                "--no-ask-password",
            ])
            .arg(format!("--tpm2-signature={SIGNATURE}"))
            .arg(self.credential())
            .arg(plaintext.path())
            .output()?;
        ensure!(
            !late.status.success(),
            "recovery SSH identity still unseals after initrd"
        );
        let diagnostic = String::from_utf8_lossy(&late.stderr);
        ensure!(
            diagnostic
                .contains("Couldn't find signature for this PCR bank, PCR index and public key."),
            "recovery identity rejection was not a phase failure: {diagnostic}"
        );
        Ok(())
    }
}

fn boot_log(unit: &str) -> Result<String> {
    util::output("journalctl", &["-b", "-u", unit, "-o", "cat", "--no-pager"])
}

// PE parsing is read-only. Measurements use VirtualSize, not file alignment
// padding, and must reject sections whose virtual payload is not in the file.
fn sections(image: &[u8]) -> Result<BTreeMap<&str, &[u8]>> {
    let pe = PeFile64::parse(image).context("parse PE32+ image")?;
    ensure!(pe.architecture() == Architecture::X86_64, "not x86_64 PE");
    let mut result = BTreeMap::new();
    for section in pe.sections() {
        let name = section.name()?;
        if !(MEASURED.contains(&name)
            || UNSUPPORTED.contains(&name)
            || matches!(name, ".linuxh" | ".initrdh"))
        {
            continue;
        }
        let payload = section
            .data()?
            .get(..usize::try_from(section.size())?)
            .with_context(|| format!("PE section {name} exceeds its raw payload"))?;
        ensure!(
            result.insert(name, payload).is_none(),
            "duplicate PE section {name}"
        );
    }
    Ok(result)
}

fn efi_path(esp: &Path, data: &[u8]) -> Result<PathBuf> {
    let text = std::str::from_utf8(data)?.trim_end_matches('\0');
    ensure!(
        !text.contains('/'),
        "EFI paths must use firmware separators"
    );
    let relative = text
        .strip_prefix('\\')
        .context("not an absolute EFI path")?
        .replace('\\', "/");
    let path = Path::new(&relative);
    ensure!(
        path.components().all(|c| matches!(c, Component::Normal(_)))
            && path.starts_with("EFI/nixos"),
        "unsafe EFI payload path"
    );
    Ok(esp.join(path))
}

fn payload_hash(path: &Path) -> Result<[u8; 32]> {
    let mut hash = Sha256::new();
    io::copy(&mut fs::File::open(path)?, &mut hash)?;
    Ok(hash.finalize().into())
}

fn authenticated_payloads(sections: &BTreeMap<&str, &[u8]>, esp: &Path) -> Result<[PathBuf; 2]> {
    for name in UNSUPPORTED {
        ensure!(
            !sections.contains_key(name),
            "unsupported Lanzaboote measurement section {name}"
        );
    }
    for name in [".linux", ".osrel", ".cmdline", ".initrd"] {
        ensure!(sections.contains_key(name), "missing {name}");
    }
    let payload = |name: &str, hash: &str| -> Result<PathBuf> {
        let expected = *sections
            .get(hash)
            .context("missing authenticated payload hash")?;
        let path = efi_path(esp, sections[name])?;
        ensure!(
            payload_hash(&path)?.as_slice() == expected,
            "{name} payload hash mismatch"
        );
        Ok(path)
    };
    Ok([
        payload(".linux", ".linuxh")?,
        payload(".initrd", ".initrdh")?,
    ])
}

fn inputs(sections: &BTreeMap<&str, &[u8]>, esp: &Path, work: &Path) -> Result<Vec<OsString>> {
    let [kernel, initrd] = authenticated_payloads(sections, esp)?;
    let mut args = Vec::new();
    for &name in MEASURED {
        let Some(data) = sections.get(name) else {
            continue;
        };
        let staged;
        let path = match name {
            ".linux" => &kernel,
            ".initrd" => &initrd,
            _ => {
                staged = work.join(name);
                fs::write(&staged, data)?;
                &staged
            }
        };
        args.push(format!("--{}={}", &name[1..], util::path(path)?).into());
    }
    Ok(args)
}

fn measure(args: &[OsString]) -> Command {
    let mut command = Command::new("systemd-measure");
    command.args(args).args(["--bank=sha256", "--json=short"]);
    command
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PolicySignature {
    pcrs: [u8; 1],
    pkfp: String,
    pol: String,
    sig: String,
}

impl PolicySignature {
    fn validate(&self, key: &PublicKey) -> Result<()> {
        ensure!(
            self.pcrs == [11] && self.pkfp == key.policy_fingerprint(),
            "signature does not authorize the expected PCR11 authority"
        );
        ensure!(
            self.pol.len() == 64
                && self.pol.bytes().all(|b| b.is_ascii_hexdigit())
                && !STANDARD.decode(&self.sig)?.is_empty(),
            "invalid PCR policy/signature encoding"
        );
        Ok(())
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct SignatureSet<T> {
    sha256: T,
}

fn companion(image: &Path) -> PathBuf {
    let mut directory = image.as_os_str().to_os_string();
    directory.push(".extra");
    PathBuf::from(directory).join(CREDENTIAL)
}

fn managed_image(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| name.as_encoded_bytes().starts_with(b"nixos-"))
        && path.extension().is_some_and(|s| s == "efi")
}

fn managed_files(directory: &Path, matches: impl Fn(&Path) -> bool) -> Result<BTreeSet<PathBuf>> {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        // A failed installation can remove a directory that rollback recreates.
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(error) => return Err(error.into()),
    };
    let mut files = BTreeSet::new();
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_file() && matches(&path) {
            files.insert(path);
        }
    }
    Ok(files)
}

fn installed_images(esp: &Path) -> Result<BTreeSet<PathBuf>> {
    managed_files(&esp.join("EFI/Linux"), managed_image)
}

fn image_generation(path: &Path) -> Option<u32> {
    generation(path.file_name()?.to_str()?)
}

fn image_profile_number(path: &Path) -> Option<u32> {
    generation_parts(path.file_name()?.to_str()?).map(|(number, _)| number)
}

fn sign_esp(
    config: &Config,
    keys: &[PublicKey; 2],
    esp: &Path,
    retained: &BTreeMap<u32, &Path>,
) -> Result<()> {
    let mut signed = BTreeSet::new();
    for image in installed_images(esp)? {
        let image_bytes = fs::read(&image)?;
        let sections = sections(&image_bytes)?;
        let cmdline = std::str::from_utf8(sections.get(".cmdline").context("UKI cmdline")?)?
            .trim_end_matches('\0');
        let authenticated = cmdline.split_whitespace().any(|v| v == MARKER)
            && !cmdline.contains("initcall_blacklist=crb_acpi_driver_init");
        let regular = image_generation(&image);
        let number = image_profile_number(&image).context("unrecognized staged image")?;
        let system = retained
            .get(&number)
            .context("unexpected staged generation")?;
        if regular.is_some() {
            ensure_image_system(cmdline, system)?;
        }
        verify_image(config, &image)?;
        if !authenticated {
            authenticated_payloads(&sections, esp)?;
            continue;
        }
        let work = tempfile::tempdir()?;
        let args = inputs(&sections, esp, work.path())?;
        let sign = |authority: Authority, key: &PublicKey| -> Result<PolicySignature> {
            let signed: SignatureSet<[PolicySignature; 1]> =
                serde_json::from_slice(&util::command_output(
                    measure(&args)
                        .arg("sign")
                        .arg(format!(
                            "--private-key={}",
                            authority.key("private").display()
                        ))
                        .arg(format!(
                            "--public-key={}",
                            authority.key("public").display()
                        ))
                        .arg(format!("--phase={}", authority.phase())),
                )?)?;
            let [signature] = signed.sha256;
            signature.validate(key)?;
            Ok(signature)
        };
        let [root, data] = keys;
        let signatures = [sign(Authority::Root, root)?, sign(Authority::Data, data)?];
        let credential = companion(&image);
        fs::create_dir_all(credential.parent().context("credential parent")?)?;
        util::atomic_write(
            &credential,
            &serde_json::to_vec(&SignatureSet { sha256: signatures })?,
        )?;
        println!("Authorized {} for initrd/early-host", image.display());
        if let Some(number) = regular {
            ensure!(
                signed.insert(number),
                "multiple staged images for generation {number}"
            );
        }
    }
    ensure!(
        retained.keys().all(|number| signed.contains(number)),
        "not all retained boot generations received signatures; signed {signed:?}"
    );
    sync_esp(esp)
}

fn ensure_image_system(cmdline: &str, system: &Path) -> Result<()> {
    let mut init = cmdline
        .split_whitespace()
        .filter_map(|arg| arg.strip_prefix("init="));
    ensure!(
        init.next().map(Path::new) == Some(system.join("init").as_path()) && init.next().is_none(),
        "boot image does not start the expected system {}",
        system.display()
    );
    Ok(())
}

fn sync_esp(esp: &Path) -> Result<()> {
    util::run("sync", &["-f", util::path(esp)?])
}

fn publish_generations(esp: &Path, staged: &BTreeMap<PathBuf, PathBuf>) -> Result<()> {
    let mut images = Vec::new();
    let mut dependencies = Vec::new();
    for (target, source) in staged {
        let installed = boot_file_present(source, target)?;
        if managed_image(source) {
            if !installed {
                images.push((source.clone(), target.clone(), None));
            }
            let credential = companion(source);
            let destination = companion(target);
            if fs::exists(&credential)?
                && (!installed || !boot_file_present(&credential, &destination)?)
            {
                dependencies.push((
                    credential,
                    destination,
                    (!installed).then_some(target.as_path()),
                ));
            }
        } else if !installed {
            dependencies.push((source.clone(), target.clone(), None));
        }
    }

    // Use same-filesystem temporary files outside the boot entry directory.
    // A killed run may leave this directory behind, but it contains no entries.
    let temporary = esp.join(".predator-publish");
    clear_staging_directory(&temporary)?;
    let publish = |files: Vec<(PathBuf, PathBuf, Option<&Path>)>| -> Result<()> {
        for (source, target, unpublished_image) in files {
            fs::create_dir_all(&temporary)?;
            fs::create_dir_all(target.parent().context("boot publication parent")?)?;
            let mut file = NamedTempFile::new_in(&temporary)?;
            io::copy(&mut fs::File::open(&source)?, file.as_file_mut())?;
            file.as_file().sync_all()?;
            if let Some(image) = unpublished_image {
                // A failed attempt can leave a credential for an image that
                // was never published. Regenerating that image can change its
                // measured initrd, so the orphan may need to be replaced.
                ensure!(
                    !fs::exists(image)?,
                    "boot image appeared during publication"
                );
                file.persist(target)?;
            } else if !boot_file_present(&source, &target)? {
                // FAT lacks hard links. Recheck under the boot lock before
                // renaming to the unused destination.
                file.persist(target)?;
            }
        }
        Ok(())
    };
    publish(dependencies)?;
    sync_esp(esp)?;
    publish(images)?;
    sync_esp(esp)?;
    clear_staging_directory(&temporary)
}

fn boot_file_present(source: &Path, target: &Path) -> Result<bool> {
    if !fs::exists(target)? {
        return Ok(false);
    }
    // Keep even the existing credentials byte-for-byte; never replace live
    // boot files in place during pruning.
    ensure!(
        payload_hash(source)? == payload_hash(target)?,
        "different data at existing boot path {}",
        target.display()
    );
    Ok(true)
}

fn retire_generations(
    esp: &Path,
    staged: &BTreeMap<PathBuf, PathBuf>,
    previous: &BTreeSet<PathBuf>,
) -> Result<()> {
    let obsolete: Vec<_> = previous
        .iter()
        .filter(|path| !staged.contains_key(*path))
        .collect();
    for image in obsolete.iter().filter(|path| managed_image(path)) {
        fs::remove_file(image)?;
    }
    // Durable removal of menu entries must precede deletion of their
    // credentials and payloads, which may have been shared.
    sync_esp(esp)?;
    for path in obsolete.into_iter().filter(|path| !managed_image(path)) {
        fs::remove_file(path)?;
    }
    retire_unreferenced_companions(esp, staged)?;
    sync_esp(esp)
}

fn clear_staging_directory(path: &Path) -> Result<()> {
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn retire_unreferenced_companions(esp: &Path, retained: &BTreeMap<PathBuf, PathBuf>) -> Result<()> {
    for entry in fs::read_dir(esp.join("EFI/Linux"))? {
        let entry = entry?;
        let directory = entry.path();
        let image = directory.with_extension("");
        if entry.file_type()?.is_dir()
            && directory.extension().is_some_and(|ext| ext == "extra")
            && image_profile_number(&image).is_some()
            && managed_image(&image)
            && !retained.contains_key(&image)
        {
            match fs::remove_file(directory.join(CREDENTIAL)) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
            match fs::remove_dir(&directory) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::DirectoryNotEmpty => {}
                Err(error) => return Err(error.into()),
            }
        }
    }
    Ok(())
}

fn verify_image(config: &Config, image: &Path) -> Result<()> {
    util::run(
        "sbverify",
        &[
            "--cert",
            util::path(&config.certificate)?,
            util::path(image)?,
        ],
    )
}

struct BootSnapshot {
    default: String,
    artifacts: BTreeSet<PathBuf>,
    work: TempDir,
}

#[derive(Deserialize, Debug)]
struct BootEntry {
    id: String,
    path: Option<PathBuf>,
    #[serde(rename = "isDefault")]
    is_default: bool,
}

fn boot_entries_on(esp: &Path, preview: bool) -> Result<Vec<BootEntry>> {
    let mut command = Command::new("bootctl");
    command
        .args(["list", "--json=short", "--esp-path"])
        .arg(esp);
    if preview {
        command.env("SYSTEMD_RELAX_ESP_CHECKS", "1");
    }
    Ok(serde_json::from_slice(&util::command_output(
        &mut command,
    )?)?)
}

/// The image to preserve: the one the next boot would actually use.
///
/// `bootctl list` also reports the stale efivar entries of the last boot, so a
/// flagged entry can point at a generation whose image was already garbage
/// collected, and a wildcard `default` in `loader.conf` flags nothing on this
/// ESP at all. Prefer a flagged image that is really installed, and otherwise
/// fall back to the newest plain generation, the image a `nixos-*` wildcard
/// default boots.
fn boot_image<'a>(entries: &'a [BootEntry], esp: &Path) -> Result<&'a BootEntry> {
    let images = esp.join("EFI/Linux");
    let installed = |entry: &BootEntry| {
        entry
            .path
            .as_deref()
            .is_some_and(|path| path.starts_with(&images))
    };
    if let Some(entry) = entries
        .iter()
        .find(|entry| entry.is_default && installed(entry))
    {
        return Ok(entry);
    }
    entries
        .iter()
        .filter(|entry| installed(entry))
        .filter_map(|entry| Some((generation(&entry.id)?, entry)))
        .max_by_key(|(number, _)| *number)
        .map(|(_, entry)| entry)
        .context("no managed Predator generation is installed under EFI/Linux")
}

/// The generation number in `nixos-generation-<number>-<hash>.efi`, or `None`
/// for specialisation images. A plain image is what a wildcard default picks in
/// practice, since only its hex hash follows the generation number.
fn generation(id: &str) -> Option<u32> {
    let (number, suffix) = generation_parts(id)?;
    (!suffix.contains("specialisation-")).then_some(number)
}

fn generation_parts(id: &str) -> Option<(u32, &str)> {
    let rest = id.strip_prefix("nixos-generation-")?;
    let (number, suffix) = rest.split_once('-')?;
    Some((number.parse().ok()?, suffix))
}

impl BootSnapshot {
    fn capture(config: &Config, default: &BootEntry) -> Result<Self> {
        let image = default
            .path
            .as_deref()
            .context("default entry has no image to preserve")?;
        let image_bytes = fs::read(image)
            .with_context(|| format!("the image to preserve is missing: {}", image.display()))?;
        verify_image(config, image).context("previous default image is not authenticated")?;
        let sections = sections(&image_bytes)?;
        let [kernel, initrd] = authenticated_payloads(&sections, &config.esp)
            .context("previous default payloads are not authenticated")?;
        let work = tempfile::tempdir_in(STATE)?;
        let save = |target: &Path| -> Result<()> {
            let relative = target.strip_prefix(&config.esp)?;
            copy_file(target, &work.path().join(relative))
        };
        for path in [kernel.as_path(), initrd.as_path(), image] {
            save(path)?;
        }
        let artifacts = boot_artifacts(&config.esp)?;
        for image in artifacts.iter().filter(|p| managed_image(p)) {
            let credential = companion(image);
            match fs::read(&credential) {
                Ok(bytes) => {
                    let backup = work.path().join(credential.strip_prefix(&config.esp)?);
                    fs::create_dir_all(backup.parent().context("snapshot credential parent")?)?;
                    fs::write(backup, bytes)?;
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        save(&config.esp.join("loader/loader.conf"))?;
        fs::write(work.path().join("default-entry"), &default.id)?;
        Ok(Self {
            default: default.id.clone(),
            artifacts,
            work,
        })
    }

    fn restore_files(&self, esp: &Path) -> Result<()> {
        let restore = |source: &Path, target: &Path| -> Result<()> {
            let bytes = fs::read(source)?;
            if !fs::exists(target)? || fs::read(target)? != bytes {
                fs::create_dir_all(target.parent().context("boot restore parent")?)?;
                util::atomic_write(target, &bytes)?;
            }
            Ok(())
        };
        let mut images = Vec::new();
        let mut companions = Vec::new();
        for directory in ["EFI/nixos", "EFI/Linux"] {
            for entry in fs::read_dir(self.work.path().join(directory))? {
                let entry = entry?;
                let source = entry.path();
                let target = esp.join(source.strip_prefix(self.work.path())?);
                let kind = entry.file_type()?;
                if kind.is_file() {
                    if directory == "EFI/Linux" {
                        images.push((source, target));
                    } else {
                        restore(&source, &target)?;
                    }
                } else {
                    ensure!(
                        directory == "EFI/Linux"
                            && kind.is_dir()
                            && source.extension().is_some_and(|e| e == "extra"),
                        "unexpected boot snapshot entry {}",
                        source.display()
                    );
                    companions.push((source, target));
                }
            }
        }
        for (source, target) in companions {
            let image = target.with_extension("");
            if fs::exists(&image)? || images.iter().any(|(_, path)| *path == image) {
                restore(&source.join(CREDENTIAL), &target.join(CREDENTIAL))?;
            }
        }
        sync_esp(esp)?;
        for (source, target) in images {
            restore(&source, &target)?;
        }
        sync_esp(esp)
    }

    fn restore(&self, config: &Config) -> Result<()> {
        // Reclaim the failed update before restoring the protected default.
        self.discard_new_artifacts(&config.esp)?;
        self.restore_files(&config.esp)?;
        fs::create_dir_all(config.esp.join("loader"))?;
        util::atomic_write(
            &config.esp.join("loader/loader.conf"),
            &fs::read(self.work.path().join("loader/loader.conf"))?,
        )?;
        boot_default(config, &self.default)?;
        util::atomic_write(
            &Path::new(STATE).join("failed-install-default.json"),
            &serde_json::to_vec(&self.default)?,
        )?;
        util::run("sync", &["-f", util::path(&config.esp)?])
    }

    fn discard_new_artifacts(&self, esp: &Path) -> Result<()> {
        let installed = boot_artifacts(esp)?;
        let new: Vec<_> = installed.difference(&self.artifacts).collect();
        for image in new.iter().filter(|path| managed_image(path)) {
            fs::remove_file(image)?;
        }
        sync_esp(esp)?;
        for artifact in new {
            if !managed_image(artifact) {
                fs::remove_file(artifact)?;
                continue;
            }
            let credential = companion(artifact);
            let directory = credential.parent().context("companion directory")?;
            if fs::exists(directory)? {
                fs::remove_dir_all(directory)?;
            }
        }
        sync_esp(esp)
    }
}

fn boot_artifacts(esp: &Path) -> Result<BTreeSet<PathBuf>> {
    let mut artifacts = installed_images(esp)?;
    artifacts.extend(managed_files(&esp.join("EFI/nixos"), |path| {
        path.file_name().is_some_and(|name| {
            let name = name.as_encoded_bytes();
            name.starts_with(b"kernel-") || name.starts_with(b"initrd-")
        })
    })?);
    Ok(artifacts)
}

fn copy_file(source: &Path, target: &Path) -> Result<()> {
    fs::create_dir_all(target.parent().context("boot backup parent")?)?;
    fs::copy(source, target)
        .with_context(|| format!("copy {} to {}", source.display(), target.display()))?;
    Ok(())
}

fn boot_default(config: &Config, entry: &str) -> Result<()> {
    util::run(
        "bootctl",
        &["--esp-path", util::path(&config.esp)?, "set-default", entry],
    )
}

fn install(config: &Config, esp_changed: &mut bool) -> Result<()> {
    ensure!(
        !fs::exists(LOADER_ONESHOT)?,
        "consume or clear the one-shot boot entry before installing a new system"
    );
    let keys = signing_keys()?;
    for (authority, key) in Authority::ALL.into_iter().zip(&keys) {
        println!(
            "{} authority SHA256={}",
            authority.name(),
            key.fingerprint()
        );
    }
    config.recovery_identity.prepare(&keys[0])?;
    let profile = SystemProfile::read()?;
    let entries = boot_entries_on(&config.esp, false)?;
    let default = boot_image(&entries, &config.esp)?;
    let default_image = default
        .path
        .as_deref()
        .context("missing default boot image")?;
    let generations = install_generations(
        &profile,
        &fs::canonicalize("/run/booted-system")?,
        image_profile_number(default_image).context("default image has no system generation")?,
        SystemTime::now(),
    )?;
    let retained = profile.systems(generations)?;
    let snapshot = BootSnapshot::capture(config, default)?;
    let stage = snapshot.work.path().join("esp");
    let staged = stage_generations(
        config,
        &keys,
        &retained,
        snapshot.work.path(),
        &snapshot.artifacts,
    )?;
    ensure!(
        staged.contains_key(default_image),
        "staged install would lose the previous boot default"
    );
    for path in LOADER_IMAGES {
        verify_image(config, &stage.join(path))?;
    }
    profile.check_unchanged()?;
    ensure!(
        !fs::exists(LOADER_ONESHOT)?,
        "one-shot boot entry changed during install"
    );

    *esp_changed = true;
    let result = (|| {
        publish_generations(&config.esp, &staged)?;
        for path in LOADER_IMAGES.into_iter().chain(["loader/loader.conf"]) {
            let target = config.esp.join(path);
            let bytes = fs::read(stage.join(path))?;
            if !fs::exists(&target)? || fs::read(&target)? != bytes {
                fs::create_dir_all(target.parent().context("bootloader file parent")?)?;
                util::atomic_write(&target, &bytes)?;
            }
        }
        sync_esp(&config.esp)?;
        profile.check_unchanged()?;
        ensure!(
            !fs::exists(LOADER_ONESHOT)?,
            "one-shot boot entry changed during install"
        );
        retire_generations(&config.esp, &staged, &snapshot.artifacts)
    })();
    if let Err(error) = result {
        if let Err(restore) = snapshot.restore(config) {
            let retained = snapshot.work.keep();
            return Err(restore.context(format!(
                "installation failed: {error:#}; restoring boot also failed; backup retained at {}",
                retained.display()
            )));
        }
        *esp_changed = false;
        snapshot
            .work
            .close()
            .context("remove restored boot snapshot")?;
        return Err(error.context("restored previous boot image, payloads and signatures"));
    }
    let pin = Path::new(STATE).join("failed-install-default.json");
    match fs::read(&pin) {
        Ok(bytes) => {
            let pinned: String = serde_json::from_slice(&bytes)?;
            if pinned == snapshot.default {
                boot_default(config, "")?;
            }
            fs::remove_file(pin)?;
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    snapshot.work.close()?;
    println!(
        "Installed signed Predator generations {:?}",
        retained.keys()
    );
    Ok(())
}

#[derive(Deserialize)]
struct LuksHeader {
    tokens: BTreeMap<String, Token>,
}

#[derive(Deserialize)]
#[serde(tag = "type")]
enum Token {
    #[serde(rename = "systemd-tpm2")]
    Tpm(TpmToken),
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct TpmToken {
    keyslots: [String; 1],
    #[serde(rename = "tpm2-pcrs")]
    pcrs: [u8; 1],
    #[serde(rename = "tpm2-pcr-bank")]
    bank: String,
    #[serde(rename = "tpm2_pubkey_pcrs")]
    public_pcrs: [u8; 1],
    #[serde(rename = "tpm2_pubkey")]
    public_key: String,
    #[serde(rename = "tpm2_pubkey_ref")]
    policy_ref: Option<String>,
}

impl TpmToken {
    fn slot(&self, key: &PublicKey) -> Result<&str> {
        ensure!(
            self.pcrs == [7]
                && self.bank == "sha256"
                && self.public_pcrs == [11]
                && self.policy_ref.as_deref().is_none_or(str::is_empty),
            "unexpected TPM authorization policy"
        );
        ensure!(
            key.matches_token_key(&self.public_key)?,
            "wrong TPM signing authority"
        );
        Ok(&self.keyslots[0])
    }
}

fn mapper(name: &str) -> String {
    if name == "root" {
        "crypt-root".into()
    } else {
        format!("{name}-crypt")
    }
}

fn boot_slot_proof(log: &str, token: &str, slot: &str, mapper: &str) -> bool {
    // Digest verification is only an attempt. Require its successful mapping
    // activation without crossing into another token/passphrase/service attempt.
    let steps = [
        "Completed TPM2 key unsealing".to_owned(),
        format!("Trying to open keyslot {slot} with token {token} (type systemd-tpm2)."),
        format!("Trying to open LUKS2 keyslot {slot}."),
        format!("Verifying key from keyslot {slot}, digest"),
        "Loading key (type logon,".to_owned(),
        format!("dm resume {mapper} "),
        format!("Finished Cryptography Setup for {mapper}."),
    ];
    let mut next = 0;
    for line in log.lines() {
        if line.contains(&steps[next]) {
            next += 1;
            if next == steps.len() {
                return true;
            }
        } else if line.contains(&steps[0]) {
            next = 1;
        } else if line.contains(" failed")
            || line.contains("Failed ")
            || line.contains(" unsuccessful")
            || line.contains("Beginning attempt ")
            || line.contains("Starting Cryptography Setup")
            || line.contains("Activating volume ")
            || line.contains("Trying to open keyslot ")
            || line.contains("Trying to open LUKS2 keyslot ")
            || line.contains("Verifying key from keyslot ")
            || line.contains("Key slot ")
        {
            next = 0;
        }
    }
    false
}

fn phase_policy_rejected(diagnostic: &str) -> bool {
    diagnostic.contains("No signature for current PCR policy in TPM2 signature JSON")
        && diagnostic.contains("token does not apply to current boot state")
}

fn recovery_key_proof(log: &str, fingerprint: &str) -> bool {
    let Some((_, attempt)) = log.rsplit_once("Starting Unseal initrd recovery SSH identity") else {
        return false;
    };
    let Some((completed, _)) = attempt.split_once("Finished Unseal initrd recovery SSH identity")
    else {
        return false;
    };
    completed.contains(fingerprint)
        && !completed.contains("Failed ")
        && !completed.contains(" failed")
}

struct BootPhases {
    separator: bool,
    remaining: &'static [&'static str],
}

impl BootPhases {
    fn current() -> Result<Self> {
        // Short-lived senders can exit before journald resolves their unit.
        // Native event fields survive; trust only root's current-boot events.
        Self::parse(&util::output(
            "journalctl",
            &[
                "-b",
                "_UID=0",
                "MESSAGE_ID=3f7d5ef3e54f4302b4f0b143bb270cab",
                "--output=json",
                "--output-fields=PCR,MEASURING",
                "--no-pager",
                "--quiet",
            ],
        )?)
    }

    fn parse(log: &str) -> Result<Self> {
        #[derive(Deserialize)]
        struct Measurement<'a> {
            #[serde(borrow, rename = "PCR")]
            pcr: Cow<'a, str>,
            #[serde(borrow, rename = "MEASURING")]
            word: Cow<'a, str>,
        }
        let mut phases = Self {
            separator: false,
            remaining: &["enter-initrd", "leave-initrd", "sysinit", "ready"],
        };
        for line in log.lines() {
            let event: Measurement<'_> = serde_json::from_str(line)?;
            if event.pcr == "7" && event.word == "os-separator" {
                phases.separator = true;
            }
            if event.pcr == "11" && phases.remaining.first() == Some(&event.word.as_ref()) {
                phases.remaining = &phases.remaining[1..];
            }
        }
        Ok(phases)
    }

    fn require_separator(&self) -> Result<()> {
        ensure!(self.separator, "missing PCR7 OS separator measurement");
        Ok(())
    }

    fn require_ready(&self) -> Result<()> {
        self.require_separator()?;
        ensure!(
            self.remaining.is_empty(),
            "missing or out-of-order PCR11 phase measurement: {}",
            self.remaining[0]
        );
        Ok(())
    }
}

fn audit(config: &Config) -> Result<()> {
    ensure!(
        util::read("/proc/cmdline")?
            .split_whitespace()
            .any(|v| v == MARKER),
        "not booted into authenticated generation"
    );
    let system = fs::canonicalize("/run/booted-system")?;
    ensure!(
        system == fs::canonicalize("/run/current-system")?,
        "activated generation not booted"
    );
    let keys = public_keys()?;
    let signatures = fs::read(SIGNATURE)?;
    let signed: SignatureSet<[PolicySignature; 2]> = serde_json::from_slice(&signatures)?;
    for (signature, key) in signed.sha256.iter().zip(&keys) {
        signature.validate(key)?;
    }
    fs::create_dir_all("/run/systemd")?;
    util::atomic_write(
        Path::new("/run/systemd/tpm2-pcr-signature.json"),
        &signatures,
    )?;
    BootPhases::current()?.require_ready()?;
    config.recovery_identity.audit()?;
    for (name, device) in config.disks.devices() {
        let metadata: LuksHeader = serde_json::from_str(&util::output(
            "cryptsetup",
            &["luksDump", "--dump-json-metadata", util::path(device)?],
        )?)
        .with_context(|| format!("{name}: invalid LUKS authorization metadata"))?;
        let mut tokens = metadata
            .tokens
            .iter()
            .filter_map(|(id, token)| match token {
                Token::Tpm(token) => Some((id, token)),
                Token::Other => None,
            });
        let (id, token) = tokens
            .next()
            .with_context(|| format!("{name}: missing TPM authorization"))?;
        ensure!(
            tokens.next().is_none(),
            "{name}: additional TPM authorization"
        );
        let key = if name == "root" { &keys[0] } else { &keys[1] };
        let slot = token
            .slot(key)
            .with_context(|| format!("{name}: invalid TPM policy"))?;
        let mapper = mapper(name);
        let unit = format!(
            "systemd-cryptsetup@{}.service",
            mapper.replace('-', "\\x2d")
        );
        let log = boot_log(&unit)?;
        ensure!(
            boot_slot_proof(&log, id, slot, &mapper),
            "{name}: no proof of boot unlock with authenticated slot {slot}"
        );
        let late = Command::new("cryptsetup")
            // test-passphrase also dlopens handlers by their ELF basename.
            .env("LD_LIBRARY_PATH", &config.token_directory)
            .arg("--external-tokens-path")
            .arg(&config.token_directory)
            .args([
                "--debug",
                "open",
                "--test-passphrase",
                "--token-only",
                "--token-id",
                id,
            ])
            .arg(device)
            .output()?;
        ensure!(
            !late.status.success(),
            "{name}: TPM release still succeeds after boot phase"
        );
        let diagnostic = format!(
            "{}\n{}",
            String::from_utf8_lossy(&late.stdout),
            String::from_utf8_lossy(&late.stderr)
        );
        ensure!(
            phase_policy_rejected(&diagnostic),
            "{name}: rejection was not a phase policy failure: {diagnostic}"
        );
        println!("{name}: boot used authenticated slot {slot}; late-phase token {id} rejected");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn switch_rejects_stale_unstamped_and_retagged_hermes() -> Result<()> {
        let running = tempfile::tempdir()?;
        let candidate = tempfile::tempdir()?;
        for system in [running.path(), candidate.path()] {
            fs::create_dir(system.join("etc"))?;
            fs::write(system.join("etc/hermes-release-revision"), "a".repeat(40))?;
        }
        fs::write(running.path().join("etc/hermes-release-tag"), "v1.1.10\n")?;
        let current = HermesRelease::deployed(running.path())?;
        let check = || current.check_successor(&HermesRelease::deployed(candidate.path())?);
        let tag = candidate.path().join("etc/hermes-release-tag");
        assert!(check().is_err());
        for invalid in ["v1.1.9", "v1.0.12", "v1.1.11-rc1", ""] {
            fs::write(&tag, invalid)?;
            assert!(check().is_err());
        }
        fs::write(&tag, "v1.1.10")?;
        check()?;
        let revision = candidate.path().join("etc/hermes-release-revision");
        fs::write(&revision, "b".repeat(40))?;
        assert!(check().is_err());
        fs::write(&tag, "v1.2.0")?;
        check()?;
        fs::write(&revision, "")?;
        assert!(check().is_err());
        Ok(())
    }

    fn generation_fixture(
        now: SystemTime,
        entries: &[(u32, &str, u64)],
    ) -> BTreeMap<u32, SystemGeneration> {
        entries
            .iter()
            .map(|&(number, system, hours)| {
                (
                    number,
                    SystemGeneration {
                        system: system.into(),
                        created: now - Duration::from_secs(hours * 3600),
                    },
                )
            })
            .collect()
    }

    #[test]
    fn retains_the_booted_system_and_newest_checkpoint_at_least_seven_days_old() {
        let now = SystemTime::now();
        let generations = generation_fixture(
            now,
            &[
                (226, "booted", 200),
                (227, "older", 180),
                (228, "checkpoint", 168),
                (229, "too-young", 167),
                (230, "booted", 8),
                (231, "newer-candidate", 3),
                (232, "current", 0),
            ],
        );
        assert_eq!(
            retained_generations(&generations, 232, Path::new("booted"), now).unwrap(),
            Some(GenerationRetention {
                boot_entries: BTreeSet::from([228, 230, 232]),
                aging: Some(229),
            })
        );
        assert_eq!(
            retained_generations(
                &generations,
                232,
                Path::new("booted"),
                now + Duration::from_secs(3600),
            )
            .unwrap(),
            Some(GenerationRetention {
                boot_entries: BTreeSet::from([229, 230, 232]),
                aging: Some(231),
            })
        );
    }

    #[test]
    fn waits_for_a_distinct_checkpoint_and_requires_a_booted_profile() {
        let now = SystemTime::now();
        let generations = generation_fixture(
            now,
            &[
                (226, "booted", 200),
                (230, "current", 180),
                (231, "recent", 167),
                (232, "current", 0),
            ],
        );
        assert_eq!(
            retained_generations(&generations, 232, Path::new("booted"), now).unwrap(),
            None
        );
        assert!(retained_generations(&generations, 232, Path::new("untracked"), now).is_err());
    }

    #[test]
    fn keeps_an_extra_recent_rollback_when_the_current_system_is_boot_proven() {
        let now = SystemTime::now();
        let generations = generation_fixture(
            now,
            &[
                (226, "old", 200),
                (228, "checkpoint", 170),
                (229, "recent", 18),
                (230, "booted", 0),
            ],
        );
        assert_eq!(
            retained_generations(&generations, 230, Path::new("booted"), now).unwrap(),
            Some(GenerationRetention {
                boot_entries: BTreeSet::from([228, 229, 230]),
                aging: None,
            })
        );
    }

    #[test]
    fn normal_install_bounds_the_menu_even_when_pruning_waits_for_a_checkpoint() -> Result<()> {
        let now = SystemTime::now();
        let profile = SystemProfile {
            current: 240,
            generations: generation_fixture(
                now,
                &[
                    (226, "booted", 200),
                    (230, "next-checkpoint", 150),
                    (232, "pinned-default", 100),
                    (237, "recent", 15),
                    (238, "newer", 10),
                    (239, "newest-rollback", 5),
                    (240, "current", 0),
                ],
            ),
        };
        assert_eq!(
            install_generations(&profile, Path::new("booted"), 232, now)?,
            BTreeSet::from([226, 230, 232, 239, 240])
        );
        assert_eq!(
            install_generations(&profile, Path::new("booted"), 232, now + CHECKPOINT_AGE)?,
            BTreeSet::from([226, 232, 238, 239, 240])
        );
        Ok(())
    }

    #[test]
    fn publishes_new_entries_before_retiring_old_boot_files() -> Result<()> {
        let esp = tempfile::tempdir()?;
        let stage = tempfile::tempdir()?;
        let old_image = esp.path().join("EFI/Linux/nixos-generation-226-a.efi");
        let old_payload = esp.path().join("EFI/nixos/initrd-old");
        let keep_payload = esp.path().join("EFI/nixos/kernel-shared");
        let new_image = esp.path().join("EFI/Linux/nixos-generation-230-b.efi");
        let loader = esp.path().join("loader/loader.conf");
        for path in [
            &old_image,
            &old_payload,
            &keep_payload,
            &companion(&old_image),
            &loader,
        ] {
            fs::create_dir_all(path.parent().unwrap())?;
            fs::write(path, b"original")?;
        }
        let image_source = stage.path().join(new_image.file_name().unwrap());
        fs::create_dir_all(companion(&image_source).parent().unwrap())?;
        fs::write(&image_source, b"new signed UKI")?;
        fs::write(companion(&image_source), b"new TPM signature")?;
        fs::create_dir_all(companion(&new_image).parent().unwrap())?;
        fs::write(companion(&new_image), b"orphaned TPM signature")?;
        let payload = stage.path().join("shared-kernel");
        fs::write(&payload, b"original")?;
        let staged = BTreeMap::from([
            (new_image.clone(), image_source),
            (keep_payload.clone(), payload),
        ]);
        let previous = boot_artifacts(esp.path())?;

        publish_generations(esp.path(), &staged)?;
        assert_eq!(fs::read(companion(&new_image))?, b"new TPM signature");
        assert!(old_image.exists() && companion(&old_image).exists() && old_payload.exists());

        publish_generations(esp.path(), &staged)?; // Resume after interrupting before retirement.
        retire_generations(esp.path(), &staged, &previous)?;
        assert!(!old_image.exists() && !companion(&old_image).exists() && !old_payload.exists());
        assert!(new_image.exists() && keep_payload.exists());
        assert_eq!(fs::read(loader)?, b"original");
        Ok(())
    }

    #[test]
    fn rejects_a_changed_boot_file_before_publishing_new_entries() -> Result<()> {
        let esp = tempfile::tempdir()?;
        let stage = tempfile::tempdir()?;
        let current = esp.path().join("EFI/Linux/nixos-generation-230-a.efi");
        let addition = esp.path().join("EFI/Linux/nixos-generation-226-b.efi");
        let source = stage.path().join("nixos-generation-230-a.efi");
        fs::create_dir_all(companion(&source).parent().unwrap())?;
        fs::create_dir_all(companion(&current).parent().unwrap())?;
        fs::write(&source, b"UKI")?;
        fs::write(&current, b"UKI")?;
        fs::write(companion(&source), b"expected signature")?;
        fs::write(companion(&current), b"unrecognized signature")?;
        let staged = BTreeMap::from([
            (addition.clone(), source.clone()),
            (current.clone(), source),
        ]);

        assert!(publish_generations(esp.path(), &staged).is_err());
        assert!(!addition.exists() && !companion(&addition).exists());
        assert_eq!(fs::read(companion(&current))?, b"unrecognized signature");
        Ok(())
    }

    #[test]
    fn boot_image_identity_requires_the_exact_system_init() {
        let system = Path::new("/nix/store/current");
        assert!(ensure_image_system("quiet init=/nix/store/current/init", system).is_ok());
        assert!(ensure_image_system("quiet init=/nix/store/stale/init", system).is_err());
        assert!(
            ensure_image_system(
                "init=/nix/store/current/init init=/nix/store/stale/init",
                system
            )
            .is_err()
        );
    }

    #[test]
    fn phase_measurements_use_native_fields_without_unit_attribution() {
        let events = [
            ("11", "enter-initrd"),
            ("7", "os-separator"),
            ("11", "leave-initrd"),
            ("11", "sysinit"),
            ("11", "ready"),
        ];
        let log = |events: &[(&str, &str)]| {
            events
                .iter()
                .map(|(pcr, word)| json!({"PCR": pcr, "MEASURING": word}).to_string())
                .collect::<Vec<_>>()
                .join("\n")
        };
        let ready = |events: &[(&str, &str)]| BootPhases::parse(&log(events))?.require_ready();
        assert!(ready(&events).is_ok());
        assert!(ready(&events[..4]).is_err());
        let early = BootPhases::parse(&log(&events[..2])).unwrap();
        assert!(early.require_separator().is_ok());
        assert!(early.require_ready().is_err());
        let mut wrong_pcr = events;
        wrong_pcr[1].0 = "4";
        assert!(ready(&wrong_pcr).is_err());
        let mut reordered = events;
        reordered.swap(2, 4);
        assert!(ready(&reordered).is_err());
        assert!(BootPhases::parse(&format!("{}\ninvalid", log(&events))).is_err());
        assert!(
            BootPhases::parse(&format!(
                "{}\n{{\"PCR\":\"11\",\"MEASURING\":\"quoted \\\"word\\\"\"}}",
                log(&events)
            ))
            .unwrap()
            .require_ready()
            .is_ok()
        );
    }

    #[test]
    fn disk_configuration_rejects_missing_and_unknown_roles() {
        let mut disks = json!({
            "backup1": "/dev/disk/by-id/tank1-part2",
            "backup3": "/dev/disk/by-id/tank3-part2",
            "backup4": "/dev/disk/by-id/tank4-part2",
            "fast": "/dev/disk/by-id/fast-part1",
            "root": "/dev/disk/by-id/root-part2",
            "tank1": "/dev/disk/by-id/tank1-part1",
            "tank2": "/dev/disk/by-id/tank2-part1",
            "tank3": "/dev/disk/by-id/tank3-part1",
            "tank4": "/dev/disk/by-id/tank4-part1"
        });
        assert!(serde_json::from_value::<Disks>(disks.clone()).is_ok());
        disks["unknown"] = json!("/dev/disk/by-id/other");
        assert!(serde_json::from_value::<Disks>(disks.clone()).is_err());
        disks.as_object_mut().unwrap().remove("unknown");
        disks.as_object_mut().unwrap().remove("root");
        assert!(serde_json::from_value::<Disks>(disks).is_err());
    }

    #[test]
    fn recovery_identity_proof_requires_the_latest_successful_unseal_and_pinned_key() {
        let log = "Starting Unseal initrd recovery SSH identity...\n256 SHA256:expected root@predator (ED25519)\nFinished Unseal initrd recovery SSH identity.";
        assert!(recovery_key_proof(log, "SHA256:expected"));
        assert!(!recovery_key_proof(log, "SHA256:other"));
        assert!(!recovery_key_proof(
            &log.replace("Finished", "Failed"),
            "SHA256:expected"
        ));
        assert!(!recovery_key_proof(
            &format!(
                "{log}\nStarting Unseal initrd recovery SSH identity...\n256 SHA256:other\nFinished Unseal initrd recovery SSH identity."
            ),
            "SHA256:expected"
        ));
    }

    #[test]
    fn unavailable_tpm_or_plugin_is_not_a_phase_rejection() {
        assert!(phase_policy_rejected(
            "No signature for current PCR policy in TPM2 signature JSON, token does not apply to current boot state: Device not a stream."
        ));
        for diagnostic in [
            "Parsed TPM2 PCR mask 0x80. Failed to open TPM device.",
            "Failed to load libcryptsetup-token-systemd-tpm2.so",
            "TPM signature JSON is missing",
        ] {
            assert!(!phase_policy_rejected(diagnostic));
        }
    }

    #[test]
    fn token_unlock_proof_rejects_partial_or_wrong_slot_traces() {
        let log = "Completed TPM2 key unsealing in 1s.\nTrying to open keyslot 2 with token 0 (type systemd-tpm2).\nTrying to open LUKS2 keyslot 2.\nVerifying key from keyslot 2, digest 0.\nLoading key (type logon, name cryptsetup:key) in keyring.\ndm resume crypt-root  [ opencount flush securedata ]\nFinished Cryptography Setup for crypt-root.";
        assert!(boot_slot_proof(log, "0", "2", "crypt-root"));
        assert!(!boot_slot_proof(log, "1", "2", "crypt-root"));
        assert!(!boot_slot_proof(log, "0", "3", "crypt-root"));
        assert!(!boot_slot_proof(log, "0", "2", "fast-crypt"));
        for boundary in [
            "Digest 0 verify failed with -1.",
            "Token activation unsuccessful.",
            "Beginning attempt 1 to unlock.",
            "Trying to open LUKS2 keyslot 0.",
            "Key slot 0 unlocked.",
            "Starting Cryptography Setup for crypt-root...",
        ] {
            let recovery = log.replace(
                "Loading key (type logon,",
                &format!("{boundary}\nLoading key (type logon,"),
            );
            assert!(
                !boot_slot_proof(&recovery, "0", "2", "crypt-root"),
                "{boundary}"
            );
        }
        assert!(!boot_slot_proof(
            log.split("Finished").next().unwrap(),
            "0",
            "2",
            "crypt-root"
        ));
    }

    #[test]
    fn efi_payload_paths_cannot_escape_the_authenticated_directory() {
        for invalid in [
            "EFI/nixos/x",
            "\\EFI\\nixos\\..\\..\\x",
            "\\EFI\\nixos\\/etc/passwd",
            "\\other\\x",
        ] {
            assert!(
                efi_path(Path::new("/boot"), invalid.as_bytes()).is_err(),
                "{invalid}"
            );
        }
        assert_eq!(
            efi_path(Path::new("/boot"), b"\\EFI\\nixos\\initrd-x\0").unwrap(),
            Path::new("/boot/EFI/nixos/initrd-x")
        );
    }

    fn pe_image() -> Vec<u8> {
        let mut image = vec![0; 768];
        image[..2].copy_from_slice(b"MZ");
        image[0x3c..0x40].copy_from_slice(&64u32.to_le_bytes());
        image[64..68].copy_from_slice(b"PE\0\0");
        image[68..70].copy_from_slice(&0x8664u16.to_le_bytes());
        image[70..72].copy_from_slice(&1u16.to_le_bytes());
        image[84..86].copy_from_slice(&240u16.to_le_bytes());
        image[86..88].copy_from_slice(&0x22u16.to_le_bytes());
        image[88..90].copy_from_slice(&0x20bu16.to_le_bytes());
        image[120..124].copy_from_slice(&4096u32.to_le_bytes());
        image[124..128].copy_from_slice(&512u32.to_le_bytes());
        image[144..148].copy_from_slice(&8192u32.to_le_bytes());
        image[148..152].copy_from_slice(&512u32.to_le_bytes());
        image[156..158].copy_from_slice(&10u16.to_le_bytes());
        image[196..200].copy_from_slice(&16u32.to_le_bytes());
        image[328..336].copy_from_slice(b".osrel\0\0");
        image[336..340].copy_from_slice(&4u32.to_le_bytes());
        image[340..344].copy_from_slice(&4096u32.to_le_bytes());
        image[344..348].copy_from_slice(&8u32.to_le_bytes());
        image[348..352].copy_from_slice(&512u32.to_le_bytes());
        image[364..368].copy_from_slice(&0x40000040u32.to_le_bytes());
        image[512..516].copy_from_slice(b"test");
        image
    }

    #[test]
    fn pe_measurements_exclude_padding_and_reject_truncation_and_duplicates() {
        let mut image = pe_image();
        assert_eq!(sections(&image).unwrap()[".osrel"], b"test");
        image[336..340].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(sections(&image).unwrap()[".osrel"], b"");
        image[336..340].copy_from_slice(&9u32.to_le_bytes());
        assert!(sections(&image).is_err());
        assert!(sections(&image[..80]).is_err());
        let mut image = pe_image();
        image[70..72].copy_from_slice(&2u16.to_le_bytes());
        image.copy_within(328..368, 368);
        assert!(sections(&image).is_err());
    }

    #[test]
    fn luks_tokens_distinguish_other_credentials_from_malformed_tpm_policies() {
        let header: LuksHeader = serde_json::from_value(json!({"tokens":{"0":{"type":"systemd-fido2","keyslots":["0"]}, "1":{"type":"systemd-tpm2","keyslots":["2"],"tpm2-pcrs":[7],"tpm2-pcr-bank":"sha256","tpm2_pubkey_pcrs":[11],"tpm2_pubkey":"public"}}})).unwrap();
        assert!(matches!(header.tokens["0"], Token::Other));
        assert!(matches!(header.tokens["1"], Token::Tpm(_)));
        let mut token = json!({"keyslots":["2"],"tpm2-pcrs":[7],"tpm2-pcr-bank":"sha256","tpm2_pubkey_pcrs":[11],"tpm2_pubkey":"public"});
        token["tpm2-pcrs"] = json!([0, 2, 7]);
        assert!(serde_json::from_value::<TpmToken>(token.clone()).is_err());
        token["tpm2-pcrs"] = json!([7]);
        token["tpm2_pubkey_pcrs"] = json!([]);
        assert!(serde_json::from_value::<TpmToken>(token.clone()).is_err());
        token["tpm2_pubkey_pcrs"] = json!([11]);
        token["tpm2_pubkey"] = json!(null);
        assert!(serde_json::from_value::<TpmToken>(token).is_err());
        assert!(
            serde_json::from_value::<LuksHeader>(json!({"tokens":{"0":{"type":"systemd-tpm2"}}}))
                .is_err()
        );
        assert!(
            serde_json::from_value::<SignatureSet<[PolicySignature; 2]>>(json!({"sha256":[]}))
                .is_err()
        );
    }

    #[test]
    fn measured_inputs_reject_changed_payloads_and_unknown_sections() {
        let esp = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let payloads = esp.path().join("EFI/nixos");
        fs::create_dir_all(&payloads).unwrap();
        fs::write(payloads.join("kernel"), b"kernel").unwrap();
        fs::write(payloads.join("initrd"), b"initrd").unwrap();
        let kernel_hash = Sha256::digest(b"kernel");
        let initrd_hash = Sha256::digest(b"initrd");
        let mut sections = BTreeMap::from([
            (".linux", b"\\EFI\\nixos\\kernel".as_slice()),
            (".linuxh", kernel_hash.as_slice()),
            (".initrd", b"\\EFI\\nixos\\initrd".as_slice()),
            (".initrdh", initrd_hash.as_slice()),
            (".osrel", b"ID=nixos".as_slice()),
            (".cmdline", b"init=/nix/store/system/init".as_slice()),
        ]);
        assert!(inputs(&sections, esp.path(), work.path()).is_ok());
        sections.insert(".profile", b"unsupported");
        assert!(inputs(&sections, esp.path(), work.path()).is_err());
        sections.remove(".profile");
        fs::write(payloads.join("kernel"), b"changed").unwrap();
        assert!(
            inputs(&sections, esp.path(), work.path())
                .unwrap_err()
                .to_string()
                .contains("hash mismatch")
        );
    }

    fn entry(images: &Path, id: &str, flagged: bool) -> BootEntry {
        BootEntry {
            id: id.into(),
            path: Some(images.join(id)),
            is_default: flagged,
        }
    }

    #[test]
    fn boot_image_skips_stale_efivar_entries_and_specialisations() {
        let esp = tempfile::tempdir().unwrap();
        let images = esp.path().join("EFI/Linux");
        let entries = [
            BootEntry {
                id: "nixos-generation-151-zmdz.efi".into(),
                path: Some("/sys/firmware/efi/efivars/LoaderEntries".into()),
                is_default: true,
            },
            entry(&images, "nixos-generation-155-aaaa.efi", false),
            entry(&images, "nixos-generation-156-bbbb.efi", false),
            entry(
                &images,
                "nixos-generation-157-specialisation-example-cccc.efi",
                false,
            ),
        ];
        let selected = boot_image(&entries, esp.path()).unwrap();
        assert_eq!(selected.id, "nixos-generation-156-bbbb.efi");
    }

    #[test]
    fn boot_image_keeps_a_flagged_image_that_is_installed() {
        let esp = tempfile::tempdir().unwrap();
        let images = esp.path().join("EFI/Linux");
        let entries = [
            entry(&images, "nixos-generation-155-aaaa.efi", true),
            entry(&images, "nixos-generation-156-bbbb.efi", false),
        ];
        let selected = boot_image(&entries, esp.path()).unwrap();
        assert_eq!(selected.id, "nixos-generation-155-aaaa.efi");
    }

    #[test]
    fn boot_image_fails_when_no_generation_is_installed() {
        let esp = tempfile::tempdir().unwrap();
        let error = boot_image(&[], esp.path()).unwrap_err();
        assert!(error.to_string().contains("no managed Predator generation"));
    }

    #[test]
    fn rollback_restores_default_payloads_and_only_retained_companions() {
        let esp = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let image = esp.path().join("EFI/Linux/nixos-old.efi");
        let kernel = esp.path().join("EFI/nixos/kernel-old");
        let initrd = esp.path().join("EFI/nixos/initrd-old");
        let removed = esp.path().join("EFI/Linux/nixos-removed.efi");
        let files = [
            "EFI/Linux/nixos-old.efi",
            "EFI/nixos/kernel-old",
            "EFI/nixos/initrd-old",
        ]
        .map(PathBuf::from);
        for (relative, bytes) in files
            .iter()
            .zip([b"signed UKI".as_slice(), b"kernel", b"initrd"])
        {
            let backup = work.path().join(relative);
            fs::create_dir_all(backup.parent().unwrap()).unwrap();
            fs::write(&backup, bytes).unwrap();
        }
        for (target, bytes) in [(&image, b"signature".as_slice()), (&removed, b"stale")] {
            let backup = companion(&work.path().join(target.strip_prefix(esp.path()).unwrap()));
            fs::create_dir_all(backup.parent().unwrap()).unwrap();
            fs::write(backup, bytes).unwrap();
        }
        let snapshot = BootSnapshot {
            default: "nixos-old.efi".into(),
            artifacts: BTreeSet::from([
                image.clone(),
                kernel.clone(),
                initrd.clone(),
                removed.clone(),
            ]),
            work,
        };
        fs::create_dir_all(esp.path().join("EFI/Linux")).unwrap();
        fs::create_dir_all(esp.path().join("EFI/nixos")).unwrap();
        let updated = esp.path().join("EFI/Linux/nixos-new.efi");
        let new_initrd = esp.path().join("EFI/nixos/initrd-new");
        let foreign = esp.path().join("EFI/Linux/foreign.efi");
        let directory = esp.path().join("EFI/Linux/nixos-directory.efi");
        fs::create_dir(&directory).unwrap();
        fs::write(&kernel, b"shared old kernel").unwrap();
        fs::write(&updated, b"new EFI").unwrap();
        fs::create_dir_all(companion(&updated).parent().unwrap()).unwrap();
        fs::write(companion(&updated), b"new signature").unwrap();
        fs::write(&new_initrd, vec![0; 65536]).unwrap();
        fs::write(&foreign, b"foreign EFI").unwrap();
        snapshot.discard_new_artifacts(esp.path()).unwrap();
        assert!(!updated.exists());
        assert!(!companion(&updated).exists());
        assert!(!new_initrd.exists());
        assert_eq!(fs::read(&kernel).unwrap(), b"shared old kernel");
        assert_eq!(fs::read(&foreign).unwrap(), b"foreign EFI");
        assert!(directory.is_dir());
        snapshot.restore_files(esp.path()).unwrap();
        assert_eq!(fs::read(&image).unwrap(), b"signed UKI");
        assert_eq!(fs::read(&kernel).unwrap(), b"kernel");
        assert_eq!(fs::read(&initrd).unwrap(), b"initrd");
        assert_eq!(fs::read(companion(&image)).unwrap(), b"signature");
        assert!(!companion(&removed).exists());
    }
}
