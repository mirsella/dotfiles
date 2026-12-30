# Local operations

## Desktop and agent configuration

- Plasma Manager owns the panel, widgets, wallpaper, global shortcuts, and
  KWin/input/KRunner/power/lock-screen settings in
  [`modules/home/workstation/plasma/default.nix`](../modules/home/workstation/plasma/default.nix). Port GUI changes
  there. The host `home.nix` files provide screen size, sensors, and
  hardware-specific keys only. Layout scripts apply at next login when
  changed; `~/.local/share/plasma-manager/run_all.sh` applies them now and
  restarts `plasmashell`. KWin rewrites `kglobalshortcutsrc` from memory;
  use the next login or `kglobalaccel`'s `setForeignShortcutKeys`.
- [Font rendering](../modules/home/workstation/font-rendering.nix) uses grayscale
  antialiasing and slight hinting on both workstations. At login, Plasma sets
  `FREETYPE_PROPERTIES` for desktop apps, overriding `main`'s stronger setting
  in `/etc/environment`. Log out and back in after changing the curve.
  Chromium and Electron builds that use Fontations ignore FreeType darkening.
- Home Manager installs compiled OpenCode plugins from
  [`pkgs/opencode-extensions`](../pkgs/opencode-extensions). Chezmoi owns the
  editable JSON. Add permitted OpenCode providers to `policies`; keep
  workstation `llama.cpp` on direct loopback to `llama-server`. OpenCode handles
  web search separately. The shared `pkgs/idle-watchdog` builds both
  watchdogs; OpenCode monitoring requires `opencode serve` and its v2 API.
- OpenCode's skill files are canonical. Edit `~/.config/opencode/skills`
  and save with `chezmoi re-add` after reviewing the Git changes. Home
  Manager links `~/.agents/skills` for Codex and Hermes, links each skill
  into `~/.claude/skills`, and links global instructions to
  `~/.claude/CLAUDE.md`. Claude does not read `~/.agents`; add new skill
  sources to Git and rebuild Home Manager to create their links. Do not
  track duplicate links or template the skill files.
- The [agent setup guide](agents.md#opencode-codex-claude-code-and-t3-code)
  covers writable agent installs and T3 settings, on the workstations only.
  Bootstrap seeds missing installs; it leaves existing launchers and partial
  installs alone. Arch uses pacman/AUR for other apps except Hex; Home Manager
  installs Hex and matching `kache` client/daemon builds from this flake.
- T3 portable settings live at `~/.config/t3code/portable-settings.json`.
  `chezmoi re-add` captures live settings when T3 is running; `apply` applies
  repo changes without capturing live-only edits. Edits on both sides
  [merge](workstation.md#settings-edited-on-two-computers).
  `t3 update` updates the CLI and service;
  desktop updates do not update `~/.local/bin/t3`. `t3-settings` uses the
  server runtime CLI without a watcher. It refuses a known version mismatch
  to avoid migrating the newer database; an unreadable version only warns.

## Manual system files

- `LC_TIME=en_GB.UTF-8` sets British date formats and 24-hour time.
  English-language Zen and Firefox use this time locale; Chromium and
  Helium use `LANGUAGE=en_GB:en_US`.
  On Arch, install [`locale.gen`](../dotfiles/etc/locale.gen) in `/etc`
  and run `sudo locale-gen` before applying [`locale.conf`](../dotfiles/etc/locale.conf)
  to `/etc/locale.conf` and Chezmoi's `~/.config/environment.d/10-locale.conf`.
  Locale changes take effect after a fresh login.
- On Arch, `host-tools arch-maintenance` installs root-owned Nix GC/cache
  settings, Timeshift retention, storage timers, the SSH fail2ban jail, the I/O
  scheduler udev rule, memory policy, a drop-in that clears timed-out crash
  reports, the `/usr/local/bin/pass-cli` file-key wrapper and
  `/etc/security/pam_env.conf`, which gives every session, including
  `ssh <host> <command>`, its `CARGO_HOME`, `RUSTUP_HOME` and `GNUPGHOME`, so
  commits over SSH find their signing key. The Nix daemon ignores cache
  settings from an untrusted Home Manager config. System Caddy
  (`/etc/caddy/Caddyfile`, `caddy.service`) and pacman hooks remain manual.
- Laptop uses Plasma lid defaults. Predator stays awake; `lid-screen.nix`
  blanks only its display on lid close. Its Freebox is `192.168.1.1`. SMART
  runs daily short and weekly long tests on all six drives. If the Toshiba's
  long test repeatedly aborts around 10 minutes, check USB adapter, cable,
  and power.
- `rpi` runs Debian outside this flake. Its manual
  `/etc/fail2ban/jail.d/sshd.local` uses the workstation settings. The
  `overlayroot=tmpfs` flag in `/boot/firmware/cmdline.txt` keeps the SD root
  read-only. For package maintenance, remove that flag and reboot into the
  writable root before updating. Remount `/boot/firmware` writable for kernel
  and firmware updates, then remount it read-only. After verifying the updates,
  restore `overlayroot=tmpfs` and reboot again. Check that `/media/root-ro`
  and `/boot/firmware` are read-only and that SSH and PowerControl still work.

### Main's Fortnite boot on Arch

Main boots the CachyOS-signed loader by default. Firmware entry `0000`
(`Arch Linux (CachyOS EAC)`) starts
`/boot/EFI/cachyos-eac/systemd-bootx64.efi`, and systemd-boot defaults to
`cachyos-eac.conf`. For the regular kernel, select `Arch Linux (linux-cachyos)`
in the systemd-boot menu. If the signed loader itself fails, firmware entry
`0007` (labeled `Windows Boot Manager`) starts the regular loader; select
the regular kernel there as well.

Keep both `iommu.passthrough=0` and `intel_iommu=on` in `cachyos-eac.conf`.
Fortnite's launch check asks for both even on `main`'s AMD CPU; Linux's
AMD IOMMU driver does not use the Intel option.

Run `sudo eac-status` after restarting to check the running boot. Look for
`All checks passed` for a warning-free result.

Pacman's packaged hooks rebuild initramfs images and update the normal
systemd-boot loader. `sbctl` signs the normal boot files, and the post hook
from `cachyos-eac-signing-key` preserves the EAC kernel signature. Install
main's [EFI mount check](../arch/main-boot/05-require-boot-esp.hook) to stop
package transactions before they can write boot files to the wrong place:

```sh
sudo install -Dm644 arch/main-boot/05-require-boot-esp.hook /etc/pacman.d/hooks/05-require-boot-esp.hook
```

The check requires the root of the EFI partition (`UUID=3613-BAFF`) mounted
read-write at `/boot`. Mount it before retrying a blocked transaction. If the
partition is reformatted or replaced, update the UUID in the hook and
`/etc/fstab`.

Use `paru -Syu` for system updates. Paru's `Pacman` setting runs
[`pacman-eac`](../pkgs/host-tools/src/bin/pacman-eac.rs), which starts
`arch-eac-repo.service` before pacman syncs its repositories. The service uses
a separate pacman configuration to fetch the official kernel, verifies the
CachyOS signature, and indexes the original package with `repo-add` in
`/var/lib/cachyos-eac`. A failed refresh stops the upgrade; see
`journalctl -u arch-eac-repo.service` for details. Plain `pacman -Syu` uses
the last published EAC package.

To set up the repository on `main`, install `pacman-contrib` for `paccache`
and make sure `cachyos-eac-signing-key` is installed before upgrading the
kernel. From the dotfiles checkout:

```sh
store=$(nix build .#host-tools --no-link --print-out-paths --no-update-lock-file)
sudo ln -sfn "$store" /nix/var/nix/gcroots/arch-eac-repo
gpg --dearmor < arch/main-boot/cachyos-release-key.asc |
  sudo tee /etc/pacman.d/cachyos-eac.gpg >/dev/null
sudo pacman-key --add /etc/pacman.d/cachyos-eac.gpg
sudo pacman-key --lsign-key 882DCFE48E2051D48E2562ABF3B607488DB35A47
sudo install -m644 arch/main-boot/cachyos-eac{,-upstream}.conf /etc/pacman.d/
sudo install -m644 arch/main-boot/arch-eac-repo.service /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl start arch-eac-repo.service
```

Add `Include = /etc/pacman.d/cachyos-eac.conf` once at the end of
`/etc/pacman.conf` after setup succeeds. Set `Pacman` in the active
`paru.conf` (`/etc/paru.conf` by default). Leave `LocalRepo` unset or list
only your AUR build repositories there; paru should not publish packages
to `cachyos-eac`. Reuse the `[bin]` section if it already exists:

```ini
[bin]
Pacman = /nix/var/nix/gcroots/arch-eac-repo/bin/pacman-eac
```

Then run `paru -Syu`.

The separate signed loader still needs manual updates. Replace the EFI
binary at its separate path using a verified CachyOS package. Keep both the
EAC loader and kernel out of `sbctl`'s signing list. Keep
`cachyos-eac-signing-key` installed so its mkinitcpio hook preserves the EAC
kernel signature. Do not install `systemd-boot-cachyos-signed` on this Arch
host: `bootctl update` would copy its signed binary over the normal and
fallback loaders.

## Nextcloud

On `main` and `laptop`, use the configured `nextcloud:` rclone remote. Home
Manager installs the SOPS-backed config at `~/.config/rclone/rclone.conf`.
On other hosts, check `rclone listremotes`. Keep credentials out of output,
commands, URLs, and tracked files.

```sh
rclone lsf nextcloud: --dirs-only
rclone lsjson 'nextcloud:Documents/' --max-depth 1
rclone cat 'nextcloud:Documents/notes.txt'
rclone copyto 'nextcloud:Documents/report.pdf' ./report.pdf
rclone copyto ./report.pdf 'nextcloud:Documents/report.pdf' --dry-run
```

Download only needed files to a task directory under `~/dev`. Before
overwriting with `copyto`, check whether the remote file changed. For
unattended work use `timeout 2m` and
`--retries 1 --low-level-retries 1 --contimeout 10s --timeout 30s`. Do not
use `sync`, `move`, `delete`, or `purge` without authorization for the paths.
Do not write directly to the server's data directory; it bypasses the index.
A 502 is a server/proxy error; report it without changing credentials.

The Dolphin WebDAV shortcut uses KWallet and can be added to Places. Keep
Nextcloud unmounted: unavailable mounts can stall local Trash scans.
`~/Documents/Nextcloud` is not a cloud path; the sync-client plugin is
unnecessary for WebDAV browsing.

## Voxride Google Drive

On `main` and `laptop`, `voxride-account:` opens My Drive for `lucas@voxride.com`
with full Drive access. The `refs` shortcut in Downloads opens the same folder
as `voxride-account:refs`. For shared drives, use `voxride:`. It lists each drive
as a top-level folder and uses a separate read-only token.

```sh
rclone lsf voxride-account:refs
rclone lsl voxride:cards --include '*.fla' --max-age 14d
rclone copy voxride:cards/area_tower/area_tower.fla .scratch/
```

To add a shared drive, get its ID with `rclone backend drives voxride-readonly:`
and add `"NAME=voxride-readonly,team_drive=ID:"` to `upstreams` under `[voxride]`.

If Google rejects a token (`invalid_grant`), reconnect only the affected remote:

1. The live config is a read-only link, so work on a private copy. The stub
   `xdg-open` keeps rclone from opening the link in the user's own browser:

   ```sh
   D=$(mktemp -d "$XDG_RUNTIME_DIR/voxride-drive.XXXXXX")
   install -m 600 ~/.config/rclone/rclone.conf $D/rclone.conf
   printf '#!/bin/sh\n' > $D/xdg-open; chmod +x $D/xdg-open
   ```

2. Set `remote=voxride-account:` for My Drive or `remote=voxride-readonly:` for
   the shared drives. In the background, run `PATH=$D:$PATH rclone --config
   $D/rclone.conf config reconnect "$remote" --auto-confirm > $D/log 2>&1`.
3. Open the full `http://127.0.0.1:53682/auth?state=...` link from the log in the
   `browser` MCP. Opening that address without its `state` ends the attempt.
4. Choose `lucas@voxride.com`. If Google asks for the password, let the Proton Pass
   extension fill it, or use the `pass` skill. Check that Google asks only for
   Drive access: "See and download" for `voxride-readonly:` or "See, edit,
   create and delete" for `voxride-account:`.
5. Test `rclone --config $D/rclone.conf lsf voxride-account:refs` for My Drive
   or `rclone --config $D/rclone.conf lsf voxride:cards` for shared drives. Save the
   config, commit and push it, apply Home Manager as usual, and delete `$D`. An
   uncommitted token is lost at the next deploy from another session:

   ```sh
   jq -Rs . < $D/rclone.conf | sops set --value-stdin secrets/webdav.yaml '["rclone_conf"]'
   ```

Both tokens and the Workspace MCPs use the same Google app. Don't revoke the
old token: Google can remove access for the whole app.

## SSH keys and recovery

| SSH alias | Address | Role | Accepts logins from |
| --- | --- | --- | --- |
| `rpi` / `rpi-wan` | `192.168.1.166` / `mirsella.mooo.com:222` | Raspberry Pi 4, Debian; PC power control | `main`, `laptop`, phone |
| `laptop` | `192.168.1.61` | Framework 13, Arch Linux | `main`, phone |
| `main` | `mirsella.mooo.com:2222` (LAN `.131`) | Desktop tower, Arch Linux | `laptop`, phone |
| `predator` | `mirsella.mooo.com:22` (LAN `.19`) | NixOS home server | `main`, `laptop`, phone |

`main`, `laptop`, and the phone's Termux log into the desktops and Predator with
their own `~/.ssh/id_mldsa44_ed25519` login keys. Predator authorizes them via
`modules/nixos/ssh/*.pub`; the desktops' and the Pi's `~/.ssh/authorized_keys`
are unmanaged. Predator's initrd recovery SSH accepts only the desktop keys.
Each of the three servers has a separate `/etc/ssh/ssh_host_mldsa44_ed25519_key`
for server identity. When setting up a new client, verify the server's public
host key over a trusted connection, then pin it under the address and port used
by the alias in `~/.ssh/known_hosts`.

Home Manager selects `~/.ssh/id_ed25519_rpi` for Pi access from the desktops
and `~/.ssh/id_ed25519_github` for GitHub on each of `main`, `laptop`, and
Predator. Predator and the Pi are not authorized to log into the desktops.

On Arch, after verifying key-based access, install
[`sshd-key-only.conf`](../arch/maintenance/sshd-key-only.conf) as
`/etc/ssh/sshd_config.d/00-local-key-only.conf` (root-owned, mode `0644`).
Run `sudo sshd -t` before `sudo systemctl reload sshd`, then test a new login
before closing the current session.

The Chezmoi `ssh/<hostname>` template directory and the `SSH backup: <hostname>`
notes in Proton Pass contain copies encrypted to the desktop identity and,
for Predator, also to Predator's user identity (see [Age identities](#age-identities)).
Chezmoi restores the active login keys for that hostname.
The retired `id_ed25519_age` keys exist only in those Pass notes. Nothing current
needs them: the Mighty Minions iOS VM backup is re-encrypted to the desktop
post-quantum identity.
The retired `id_ed25519_voxride` keys are also only in Pass. The Voxride
repositories now list the desktop post-quantum identity instead; restore one
only to decrypt a commit from before that switch.

### Age identities

Every secret in this repository is encrypted only to post-quantum age
identities (`age1pq1…`, ML-KEM-768 + X25519). SSH keys cannot replace them:
ML-DSA only signs. Each identity is a plaintext note in the Proton Pass
`Personal` vault; restore it there first, at mode `0600`.

| Identity (Proton Pass note) | Location | Decrypts |
| --- | --- | --- |
| `age identity: desktop (main, laptop)` | `~/.config/sops/age/keys.txt` on main and laptop | `secrets/*`, Chezmoi `.age` files, every SSH backup |
| `age identity: predator user` | `~/.config/sops/age/keys.txt` on Predator | Chezmoi `.age` files, Predator's SSH backups |
| `age identity: predator sops-nix` | `/var/lib/sops-nix/key.txt` on Predator (root) | `secrets/*` |

`~/.config/sops/age/keys.txt` is the SOPS default, so `sops` finds it in any
project. `.sops.yaml` and the `[age]` section of
[`chezmoi.toml.tmpl`](../dotfiles/private_dot_config/chezmoi/chezmoi.toml.tmpl)
list the recipients. After changing a recipient, run `sops updatekeys -y` and
then `sops rotate -i` on each file in `secrets/` (rotation replaces the data
key that old recipients could unwrap), and re-encrypt every Chezmoi `.age` file.
The note `Predator: ssh_host_ed25519_key (old sops key)` keeps the key that
SOPS used before the migration on 2026-12-12; the old desktop keys are in the
`SSH backup` notes.

### Phone (Termux)

Termux comes from Obtainium, with Termux:API. Its keys are generated on the
phone and have no backup: `id_mldsa44_ed25519` (`mirsella@phone`) and
`id_ed25519_rpi` (`mirsella@phone-rpi`). If the phone is lost, remove
`modules/nixos/ssh/phone.pub`, deploy Predator, and delete both keys from the
desktops' and the Pi's `authorized_keys`. `~/.ssh/config` is unmanaged; it
copies the aliases from `modules/home/workstation/ssh.nix`. `known_hosts` pins
the servers' host keys, verified from a desktop, under the alias addresses.

On Android, Chezmoi applies only the Nushell config and `starship.toml`
(see the allowlist at the top of `.chezmoiignore`). It has no age identity and
no Chezmoi config file, and it doesn't push:

```sh
pkg install nushell starship atuin zoxide jujutsu chezmoi git openssh
chezmoi init --apply https://github.com/mirsella/dotfiles
chsh -s nu
```

Update with `chezmoi update`. Atuin keeps local history only; it has no sync key.
