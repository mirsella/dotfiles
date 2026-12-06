use crate::util;
use anyhow::{Context, Result, ensure};
use std::{
    fs::{self, File, Permissions},
    io::ErrorKind,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::Command,
};

const PACKAGE: &str = "linux-cachyos-eac";
const TARGET: &str = "cachyos/linux-cachyos-eac";
const DATABASE: &str = "cachyos-eac.db";
const INDEXES: [&str; 2] = ["cachyos-eac.files", DATABASE];

pub fn run(config: &Path, keyring: &Path, repository: &Path) -> Result<()> {
    let staging = tempfile::tempdir_in(repository)?;
    let staging = staging.path();
    // Pacman drops privileges to its download user when fetching files.
    fs::set_permissions(staging, Permissions::from_mode(0o755))?;
    let databases = staging.join("sync-db");
    let downloads = staging.join("packages");
    for path in [&databases, &downloads] {
        fs::create_dir(path)?;
    }

    let pacman = || {
        let mut command = Command::new("/usr/bin/pacman");
        command
            .arg("--config")
            .arg(config)
            .arg("--dbpath")
            .arg(&databases)
            .arg("--cachedir")
            .arg(&downloads)
            .args(["--logfile", "/dev/null", "--noconfirm"]);
        command
    };
    util::command_output(pacman().arg("-Sy"))?;
    let filename = util::command_output(pacman().args(["-Spdd", "--print-format", "%f", TARGET]))?;
    let filename = std::str::from_utf8(&filename)?.trim();
    ensure!(
        filename.starts_with("linux-cachyos-eac-")
            && filename.ends_with("-x86_64.pkg.tar.zst")
            && filename
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b".-+_".contains(&byte)),
        "unexpected CachyOS package filename: {filename:?}"
    );

    let signature = format!("{filename}.sig");
    let package = downloads.join(filename);
    let cached_package = repository.join(filename);
    let cached_signature = repository.join(&signature);
    // Pacman can use the database signature without fetching a missing detached
    // signature for a package already in its cache. Reuse only complete pairs.
    let reused_package = cached_package.try_exists()? && cached_signature.try_exists()?;
    if reused_package {
        fs::hard_link(cached_package, &package)?;
        fs::hard_link(cached_signature, downloads.join(&signature))?;
    }
    util::command_output(pacman().args(["-Swdd", TARGET]))?;
    util::command_output(
        Command::new("/usr/bin/gpgv")
            .arg("--homedir")
            .arg(staging)
            .arg("--keyring")
            .arg(keyring)
            .arg(downloads.join(&signature))
            .arg(&package),
    )?;
    let identity = util::command_output(pacman().arg("-Qp").arg(&package))?;
    ensure!(
        std::str::from_utf8(&identity)?.split_whitespace().next() == Some(PACKAGE),
        "unexpected package name in {filename}"
    );

    for index in INDEXES {
        match fs::copy(
            repository.join(index),
            staging.join(format!("{index}.tar.zst")),
        ) {
            Ok(_) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error).with_context(|| format!("stage {index}")),
        }
    }
    util::command_output(
        Command::new("/usr/bin/repo-add")
            .args(["--new", "--prevent-downgrade", "--include-sigs"])
            .arg(staging.join(format!("{DATABASE}.tar.zst")))
            .arg(&package),
    )?;
    let updated = staging.join(DATABASE).exists();
    if !updated
        && (reused_package || !matches_published_package(&repository.join(DATABASE), &package)?)
    {
        println!("The local repository already has this CachyOS EAC release or a newer one");
        return Ok(());
    }

    // Repair missing artifacts only if they match the index currently in use.
    for name in [filename, &signature] {
        publish(&downloads.join(name), &repository.join(name))?;
    }
    File::open(repository)?.sync_all()?;
    if !updated {
        println!("Restored {filename} and its signature");
        return Ok(());
    }

    // Only switch indexes once their package is durable.
    for index in INDEXES {
        publish(
            &staging.join(format!("{index}.tar.zst")),
            &repository.join(index),
        )?;
    }
    File::open(repository)?.sync_all()?;
    println!("Published {filename}");
    Ok(())
}

fn matches_published_package(index: &Path, package: &Path) -> Result<bool> {
    let desc = util::command_output(
        Command::new("/usr/bin/bsdtar")
            .arg("-xOf")
            .arg(index)
            .arg("linux-cachyos-eac-*/desc"),
    )?;
    let desc = std::str::from_utf8(&desc)?;
    let field = |name| {
        desc.split("\n\n")
            .find_map(|entry| {
                let (key, value) = entry.trim_end().split_once('\n')?;
                (key == name).then_some(value)
            })
            .with_context(|| format!("missing {name} in {}", index.display()))
    };
    let filename = field("%FILENAME%")?;
    if !package.file_name().is_some_and(|name| name == filename) {
        return Ok(false);
    }
    let checksum = util::command_output(Command::new("/usr/bin/sha256sum").arg(package))?;
    ensure!(
        std::str::from_utf8(&checksum)?.split_whitespace().next() == Some(field("%SHA256SUM%")?),
        "the signed package {} differs from the published index",
        package.display()
    );
    Ok(true)
}

fn publish(source: &Path, destination: &Path) -> Result<()> {
    File::open(source)?.sync_all()?;
    fs::rename(source, destination).with_context(|| format!("publish {}", destination.display()))
}
