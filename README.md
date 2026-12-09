# Machine configuration

The flake discovers host directories under `hosts/` and uses each directory name
as the hostname. NixOS and standalone Arch Home Manager profiles share the same
workstation home configuration.

Every host directory exports a complete `nixosModules.<hostname>` and
`nixosConfigurations.<hostname>`. Its hardware file is required; `home.nix` also
exposes the standalone Arch `homeConfigurations.<hostname>`.

| Host | NixOS role | Machine-specific settings |
| --- | --- | --- |
| `main` | Plasma desktop | Rust CPU/GPU fan controller and NCT6798 driver |
| `laptop` | Plasma desktop | Framework RyzenAdj limits and Bluetooth audio watcher |
| `predator` | Always-on server | Secure Boot, encrypted storage, ZFS and server services |

- `modules/nixos/common.nix` owns the shared user, networking, Nix settings and Home Manager integration.
- `modules/nixos/desktop.nix` owns Plasma, audio, Bluetooth, power profiles and the shared encrypted root layout.
- `hosts/<hostname>/default.nix` selects roles and holds machine-specific system settings.
- `hosts/<hostname>/home.nix` holds workstation home settings, including the Git signing key.
- `modules/home/` contains shared home settings, NixOS packages and workstation services.
- `hardware-configuration.nix` records each machine's detected hardware and EFI partition.

## Install main or laptop

Main's Arch install uses the NVMe for its EFI partition (`p1`, mounted at
`/boot`) and Btrfs root (`p2`). The SATA SSD holds Windows `C:` (150 GiB),
NTFS data `D:` (about 780 GiB), and the Windows EFI, reserved, and recovery
partitions. Linux mounts `D:` at `/run/media/mirsella/data`.

Use `ReviOS (SATA SSD)` in systemd-boot. That automatic entry starts the
Microsoft loader on the NVMe EFI partition; its BCD points to Windows on the
SATA SSD. The NVMe firmware entry named `Windows Boot Manager` points to
systemd-boot, so putting that entry first still opens the menu. The separate
`Windows Boot Manager (SATA)` entry starts Windows directly. Keep both EFI
partitions when reinstalling Linux. If the system starts bypassing the menu,
use `sudo efibootmgr -v` to check the entry paths and order; Windows upgrades
can change them.

### Install NixOS

Both desktops install onto a LUKS2-encrypted XFS root with TPM2 auto-unlock and a
16 GiB encrypted swap partition used for hibernation. Keep the existing EFI
partition on the Linux disk. Leave Main's SATA SSD untouched.
The single XFS filesystem holds `/`, `/home` and `/nix`;
`modules/nixos/desktop.nix` records the LUKS containers and the resume device.
Both desktops use zstd zram at 100% of RAM ahead of the swap partition, run weekly
`fstrim` through the encrypted root, and main keeps its NTFS data mount.

Partitioning is destructive for the Linux partition only. Delete it, create a
16 GiB swap partition plus one large root partition, then create the containers
and the filesystem:

```sh
# main: /dev/nvme0n1, old Linux partition p2; p1 (EFI) stays. Do not modify the SATA SSD.
sudo sgdisk --delete=2 /dev/nvme0n1
sudo sgdisk --new=2:0:+16G --change-name=2:nixos-swap /dev/nvme0n1
sudo sgdisk --new=6:0:0 --change-name=6:nixos-root /dev/nvme0n1

# laptop: old LUKS root is p2; p1 (EFI) stays, the new root partition is p3.
sudo sgdisk --delete=2 /dev/nvme0n1
sudo sgdisk --new=2:0:+16G --change-name=2:nixos-swap /dev/nvme0n1
sudo sgdisk --new=3:0:0 --change-name=3:nixos-root /dev/nvme0n1

sudo cryptsetup luksFormat --type luks2 /dev/disk/by-partlabel/nixos-swap
sudo cryptsetup luksFormat --type luks2 /dev/disk/by-partlabel/nixos-root
sudo cryptsetup open /dev/disk/by-partlabel/nixos-swap cryptswap
sudo cryptsetup open /dev/disk/by-partlabel/nixos-root cryptroot
sudo mkswap /dev/mapper/cryptswap
sudo mkfs.xfs /dev/mapper/cryptroot
```

Mount the new root under `/mnt` and install from this checkout. Use the existing
EFI UUIDs: main `3613-BAFF`, laptop `F513-ECCB`.

```sh
sudo mount /dev/mapper/cryptroot /mnt
sudo mkdir /mnt/boot
sudo mount /dev/disk/by-uuid/3613-BAFF /mnt/boot
host=main
git add "hosts/$host/hardware-configuration.nix"
sudo nixos-install --flake ".#$host"
```

On the first boot, enter the LUKS passphrase when prompted, then enroll the TPM so
later boots unlock without it. `--tpm2-pcrs=7` binds the key to the secure-boot
state, so firmware updates keep working and only secure-boot changes re-prompt.

```sh
sudo systemd-cryptenroll --tpm2-device=auto --tpm2-pcrs=7 /dev/disk/by-partlabel/nixos-swap
sudo systemd-cryptenroll --tpm2-device=auto --tpm2-pcrs=7 /dev/disk/by-partlabel/nixos-root
```

`disko.nix` is Predator's separate, destructive provisioning layout and does not
apply to the desktops.

Preserve the host's encrypted SSH backup and GPG signing key when reinstalling.
Workstation SOPS secrets use `~/.ssh/id_ed25519_age`; Predator uses
`/etc/ssh/ssh_host_ed25519_key` for SOPS and recovery. See
[SSH keys and recovery](docs/local-operations.md#ssh-keys-and-recovery).
Home Manager owns the secret paths and user services on the desktops.

## Rebuild

On an installed NixOS machine, `nixos-rebuild` selects the current hostname when
the flake reference has no fragment:

```sh
sudo nixos-rebuild switch --flake /home/mirsella/dev/dotfiles
```

Predator's checkout is owned by `mirsella`, and root cannot evaluate a Git flake
owned by another user (`repository path ... is not owned by current user`), so
`sudo nixos-rebuild` fails there. Build as the owner and activate as root:

```sh
toplevel=$(nix build '/home/mirsella/dev/dotfiles#nixosConfigurations.predator.config.system.build.toplevel' --print-out-paths --no-link)
sudo predator-boot switch "$toplevel"
```

Predator's daily upgrade refreshes `nixpkgs` and selects the latest stable
Hermes release from GitHub against the deployed configuration's read-only
source in the Nix store. Before activating a different Hermes revision, it
requires the existing Hermes backup service to publish a verified backup.
The upgrade does not pull Git changes, edit `flake.lock`, or update pinned
container images such as Immich.
The timer starts checking at 04:00 local time. It waits until there are no
logins, active SSH or web connections, active Hermes work, heavy load, or running
backups or storage maintenance. It skips the day if there is no idle slot
before 06:00, or if root has less than 30 GiB free. The idle check runs
before the build, after the build, and again after any pre-switch Hermes backup.
A successful switch restarts affected services without rebooting. A new
kernel or initrd takes effect on the next manual boot.
The upgrade pings its own Healthchecks.io check only after a successful
switch. Until the dedicated ping URL is installed from the `nixos-upgrade`
key in `secrets/predator-upgrade-healthchecks.yaml` (SOPS-encrypted), the job
does not run. Set the check to a one-day period with six hours of grace
for the idle window and build. Skipped or failed runs send no ping.
Before a manual Predator deployment, stop `nixos-upgrade.timer` and wait
for any queued or running `nixos-upgrade.service` to finish. Otherwise a
build already in progress could switch the server back to its older source.
Restart the timer after the deployment if it was active before.

For the current Arch installations, use `homeConfigurations.main` or
`homeConfigurations.laptop` with standalone Home Manager. Pacman/AUR still own
their application binaries, except Hex, the CLI behind the `~/.local/bin/codexbar`
launcher (pinned in `pkgs/codexbar-cli`) and the writable agent installs below. NixOS
supplies other binaries from Nix packages.
Chezmoi continues to own editable application dotfiles; NixOS installation and
fan configuration do not run chezmoi hooks.

The workstation Home Manager profiles mask `akonadi_control.service`, including
starts requested through D-Bus. KMail, KOrganizer and other KDE PIM apps are
unused, so their Akonadi database stays off even if a package installs it again.
Remove the mask from `modules/home/workstation.nix` before using those apps.

### Workstation load

Run `peer-load` on either workstation to check the other one. Specify `main`,
`laptop`, or `predator` to check one machine, or use `peer-load --all` to
compare all three. It prints the one-minute Linux load average divided by
online logical CPUs as a percentage. Lower means less load
relative to that machine's CPU count; `100%` is one task per logical CPU on
average, and the number can go higher. This is not CPU utilization or memory
usage: Linux load also includes tasks in uninterruptible waits, such as disk I/O.

The **Computer Load** desktop widget shows all three machines and a rolling
30-minute chart. It reads the local load directly and uses the existing SSH
aliases and noninteractive login for the other two. **Keyboard Battery** shows
charge for both ZMK halves and keeps 14 days of history on each workstation,
including across Plasma restarts. After the first one-point drop, each half
shows a remaining-time range. A detected recharge starts a new estimate. The
range reflects the resolution of the whole-percent gauge, so it narrows as
more discharge is observed; it is not a guarantee about future usage. The
estimate includes elapsed idle and sleep time. Both widgets refresh every
30 seconds and leave gaps when readings are missing. The load chart starts
fresh when Plasma restarts.

### CodexBar

The widget shows the Claude subscription and the Claude Platform promotional
credit. `secrets/codexbar.yaml` holds the shared CodexBar config
snapshot, encrypted with SOPS for the existing age recipients. Keep API keys out
of `~/.config/codexbar/config.json`.

NixOS installs the pinned CLI and Plasma widget through the workstation profile.
Home Manager installs the patched widget on Arch too, and the widget's
`~/.local/bin/codexbar` launcher runs the pinned Nix CLI on every host (0.85.0
crashes on the Claude Platform probe). A pacman `codexbar-cli` is optional. On
Arch, activate Home Manager:

```sh
home_profile=$(nix build ".#homeConfigurations.$(hostname).activationPackage" --no-link --print-out-paths)
"$home_profile/activate"
codexbar usage --provider claude --format json
```

After pulling dotfiles updates on another workstation, repeat the activation.
Refresh the Plasma widget after changing its credentials.
Claude uses each machine's own local login.

### OpenCode, Codex, Claude Code and T3 Code

The workstations set `programs.agent-tools.enable` in
`modules/home/workstation.nix`, and Home Manager runs the Nix-built
`bootstrap-agent-tools` helper during activation. Predator installs none of
these agents; its Hermes runs its own Nix Claude Code. The helper seeds missing
official standalone installs: the latest OpenCode v2 and stable Codex CLIs,
Claude Code CLI (pinned seed), and the latest T3 nightly CLI and desktop AppImage.
Existing installs are left untouched. To apply just this bootstrap
without switching the rest of a host's configuration:

```sh
mkdir -p ~/.local/state/agent-tools
nix build .#agent-tools --out-link ~/.local/state/agent-tools/bootstrap
~/.local/state/agent-tools/bootstrap/bin/bootstrap-agent-tools
```

On NixOS, use the Home Manager module's bootstrap package, which includes the
AppImage runtime, instead of the default Arch launcher:

```sh
nix build \
  .#nixosConfigurations.main.config.home-manager.users.mirsella.programs.agent-tools.package \
  --out-link ~/.local/state/agent-tools/bootstrap
```

Then run the same bootstrap helper above. Bootstrap registers
`~/.local/state/agent-tools/installed` as a Nix GC root. The desktop launchers and
service drop-in use that stable path. Rebuilding or removing the build out-link
does not unprotect the installed package. Bootstrap updates the installed root
only after the native installs succeed; it does not retain old package roots.

Nix builds the Rust helpers and caches package outputs. Cargo compilation
directories are temporary, not part of the installed package. For interactive
Cargo work, use the crate's ignored `pkgs/<crate>/target/` directory.

OpenCode lives at `~/.opencode/bin/opencode`, linked from `~/.local/bin`.
Codex lives under `~/.codex/packages/standalone`, and T3's CLI releases under
`~/.t3/runtime/versions`. Claude Code uses Anthropic's native layout:
`~/.local/bin/claude` links into `~/.local/share/claude/versions`. The desktop
AppImage is a writable file at
`~/.local/share/t3code/app/T3-Code-nightly.AppImage`. OpenCode, Codex and T3
download from their official sources only on first install. Bootstrap leaves
existing launchers, runtimes, the T3 service and the AppImage alone. If a launcher is
broken or missing from an existing install, repair it manually. `opencode upgrade`,
`codex update`, `claude update`, `t3 update`,
and the desktop's updater own subsequent releases.
Claude Code also auto-updates in the background, and T3's Claude provider runs
`claude update` itself.

Chezmoi configures Codex's built-in OpenAI provider to use the local Sleev
gateway. For standalone Claude Code, it merges
[Sleev's HTTPS proxy settings](https://sleev.ai/docs/harness-setup/claude-code)
into `~/.claude/settings.json` once the gateway creates its CA and shell
prefix. If you already ran Chezmoi before starting the gateway, rerun
`chezmoi apply --parent-dirs ~/.claude/settings.json` after it starts.
Restart any running Claude Code sessions to pick up the settings.

Nix supplies the `t3code`/`t3code-nightly` launchers and desktop menu entry. On
NixOS the launcher uses `appimage-run`; Arch runs the AppImage directly. A service
drop-in puts `~/.local/bin` first in T3's PATH while preserving existing shell
exports without overriding T3's temporary directory. On Arch it adds
`~/.nix-profile/bin` if missing, after native tools. On NixOS it adds the
NixOS profiles so tools are available even when the user manager inherited a
different PATH. Bootstrap installers use their default temporary directories.
T3 owns its background-service unit and updater state. Bootstrap sets up the
service on a fresh CLI install if the user manager is available; otherwise run
`t3 service install` to set it up later. `t3 update` repoints T3's tracked CLI
launchers. For a noninteractive update, run `t3 update --yes` outside the T3
service, for example in an SSH shell, to allow it to restart the server.
If the CLI changed versions but the old server is still running, run
`~/.local/bin/t3 service restart`. Desktop-app updates do not update
`~/.local/bin/t3`. `t3-settings`
runs the running server's own runtime CLI, so a stale launcher does not break
capture or sync. Home Manager runs no settings watcher and no CLI-alignment
unit.

Chezmoi stores portable T3 preferences and project registrations in
`~/.config/t3code/portable-settings.json`. The Nix-built `t3-settings` helper
captures fields listed in `pkgs/host-tools/src/t3-settings-allowlist.json`.
It excludes credentials, provider environment variables, browser profiles,
saved connections, microphone devices, extra tracked project folders,
onboarding state and window geometry. Raw `~/.t3` and Electron profile
directories are ignored by chezmoi. Conversations and attachments need a
separate backup.
T3 launches its own OpenCode server for providers without `serverUrl`.
The drop-in installed by `bootstrap-agent-tools` sets their `OPENCODE_CONFIG`
to the packaged config before every T3 service start. It hides native
scheduling, delegation, and session/worktree tools in T3. Standalone OpenCode
keeps those tools and owns the shared queue. Use a separate provider instance
for external servers. After manually running bootstrap, run
`systemctl --user daemon-reload`. The first activation needs a full T3 service
restart when work is idle; an in-app update alone does not run the hook.
Once applied, the provider setting persists across updates. A provider with a
custom `OPENCODE_CONFIG` keeps it, and legacy settings must first be migrated by T3.
The shared standalone service on port 14096 was retired. If an instance uses a
local service, sync reads its password from `~/.config/opencode/service.json`
into local T3 settings; the next `chezmoi apply` refreshes it after rotation.
The password stays out of portable captures and Git.
Other endpoints keep their own credentials. GitHub device authorization and
agent-provider logins remain device-local.
Capture and apply report unknown field paths without printing their values.
Add a field to the allowlist to capture it, or set its rule to `false` to
explicitly ignore it. Known exclusions do not produce warnings.
When a repository update adds new portable fields, rebuild the `t3-settings`
helper before running `chezmoi apply` with the updated bundle.

Capture writes a version 2 snapshot of all allowlisted persisted values,
including explicit `false` and `null`. Apply resets omitted managed keys to
the destination T3 server's defaults. This also syncs switches that T3 turns
off by deleting their saved value, rather than leaving an older machine's
enabled setting untouched. Unknown fields and device-local exclusions stay
intact. Keybindings and other lists are replaced in full.

Snapshots do not need a desktop AppImage or extracted defaults, so capture and
sync work without a desktop session and while the desktop and server versions differ.
The helper still requires its runtime CLI to match the running server.
Legacy version 1 bundles retain their sparse-merge behavior and default-pruning
version guard; `--allow-version-mismatch` bypasses that guard without pruning,
and `apply --remove-absent` explicitly resets their omitted managed keys.
An existing pruned v1 baseline may need `sync --force-apply` or
`sync --force-capture` once when adopting v2; the helper does not guess which
previously omitted values were defaults.

Preferences changed in the app are captured into the portable bundle when
`chezmoi re-add` runs. Repository changes reach T3 when `chezmoi apply` (or
`chezmoi update`) runs its post-hook: `t3-settings sync --if-running
--no-capture` applies bundle changes but never writes live-only changes back
into the chezmoi-managed bundle. When both sides changed, sync stops with both
diffs and leaves settings unchanged. Resolve a conflict with
`t3-settings sync --force-capture` (live wins) or `--force-apply` (bundle wins);
after a live-wins capture, run `chezmoi re-add` to save it to the source. The
hook skips when no T3 server is running and passes `--dry-run` when chezmoi is
previewing. There is no background watcher. Every overwrite, adoption, and
conflict is archived with before/after snapshots under
`~/.local/state/agent-tools/t3-settings-history/` for recovery. If apply reports
live-only changes, run `re-add` to save them.

To capture and commit the bundle to Git:

```sh
chezmoi re-add ~/.config/t3code/portable-settings.json
git diff -- dotfiles/private_dot_config/t3code/private_portable-settings.json
```

The `re-add` pre-hook runs `t3-settings capture --if-running` to refresh the
local portable bundle before chezmoi copies it into the source. Captures
attempted with no live T3 server skip with a diagnostic; capture errors stop
`re-add`. Its post-hook records the sync baseline only when the source copy
matches the captured bundle. A dry run, failed re-add, or re-add of an unrelated
file does not acknowledge settings that were never saved into the repository.
The hook also runs for targeted and dry-run invocations: it refreshes the local
bundle, while chezmoi controls which files are saved. To save only T3 settings,
use `chezmoi re-add ~/.config/t3code/portable-settings.json`.
The `apply` and `update` post-hooks run
`t3-settings sync --if-running --no-capture` after chezmoi writes managed files,
so a normal `chezmoi apply` or `chezmoi update`
applies repository changes without modifying the portable bundle. Live-only
changes are reported and left for `chezmoi re-add`; a conflict stops the hook
and leaves both sides unchanged. Resolve it with the force flags, then run
`re-add` if live settings won. Chezmoi's usual automatic commit and push apply.
Review other repository changes before `re-add`; automatic commits can include
unrelated staged changes, and the captured bundle includes project script
commands and URLs. On each receiving machine, `chezmoi update` must first pull
the repository successfully; it does not resolve Git conflicts or divergent work
for you. `chezmoi update --apply=false` only pulls and does not sync settings.
Do not `chezmoi add` the live T3 settings files.

Completed migration backups under `~/dev/opencode-v1-backups` can be enrolled
with `host-tools agent-tools-backups enroll <bundle-directory>`. The weekly
Home Manager timer keeps the newest two enrolled bundles and every enrolled
bundle younger than 30 days. It prunes complete bundle directories together;
unenrolled directories and symlinks are excluded. Preview retention with
`host-tools agent-tools-backups prune --dry-run`.

`t3-settings capture` can refresh the local bundle separately without committing
or pushing. Home Manager installs its launcher at `~/.local/bin/t3-settings`.
Before the next activation, build the bootstrap package above and create the
same launcher link if it is absent:

```sh
ln -s ~/.local/state/agent-tools/installed/bin/t3-settings ~/.local/bin/t3-settings
```

Run `chezmoi init` to regenerate the hooks in `~/.config/chezmoi/chezmoi.toml`
on an existing machine. That config is generated from the source template, not
managed as a normal destination file.

On another machine, clone the project checkouts, start the T3 server, then:

```sh
chezmoi apply ~/.config/t3code/portable-settings.json
t3-settings apply --dry-run
t3-settings apply
```

Apply merges allowed fields and preserves local credentials and unlisted
settings outside lists. List settings, including keybindings, favorites,
model options and project scripts, are replaced in full; unknown fields
inside their items are not preserved. Version 2 snapshots reset omitted managed
preferences to T3 defaults; legacy version 1 bundles leave them unchanged unless
`--remove-absent` is given. Project paths under the source user's home become
`~/...`; registration uses T3's
project API and maps overrides to the destination IDs. Project settings use
T3's canonical overrides; derived legacy views stay local. Missing checkouts
are skipped with a warning; clone them and apply again. Existing conversations and
projects outside the bundle are preserved. Saved server exposure and local
environment preferences apply too. Close the settings editor while restoring,
then restart the desktop to reload client preferences. Neither command clones
repositories or restores authentication. Connections must be paired locally.

T3 Connect's mobile activity publishing is account-linked state, not a portable
setting. On each signed-in host, use `t3 connect publish` to enable push
notifications and Live Activities, and `t3 connect status` to verify it. Keep
Connect credentials and device pairings out of the bundle.

Predator's Hermes uses T3 Code's third-party MCP over T3 Connect HTTPS. Nix
configures `t3-laptop` and `t3-main`; each needs a separate OAuth approval:

```sh
ssh -t predator '/run/current-system/sw/bin/hermes mcp login t3-laptop'
ssh -t predator '/run/current-system/sw/bin/hermes mcp login t3-main'
```

Open the URL printed by Hermes and approve with your T3 account. If you use a
sign-in code instead, create it on the workstation you're connecting. Select
**Read only** unless Hermes needs to start, message, or stop T3 threads. Paste
the final redirect URL into the SSH prompt even if the browser reports a
localhost connection error.

On Predator, verify with `hermes mcp test t3-laptop` and
`hermes mcp test t3-main`. Use `/reload-mcp` in an existing Hermes chat to
refresh its tools. T3 grants expire after 30 days; repeat the login to renew
them, or revoke access under **Settings → Sharing & access** on the relevant
T3 environment. Tokens stay in Hermes's private cache.

Hermes's main model is Opus 5.5 on the Claude subscription, through Nous's
`claude-subscription-directsdk` provider plugin (pinned in Nix). The plugin
drives the unmodified Claude Code CLI with the owner's own login, so sign in
once on Predator:

```sh
ssh -t predator 'claude auth login'
```

It stops sending requests once the plan limit is reached instead of drawing
paid extra usage. Auxiliary tasks use Sonnet, and next-prompt suggestions use
Haiku, on the same login.

### Hex voice dictation

`modules/home/hex.nix` starts Hex with the graphical session on main and laptop.
Home Manager owns `hex.service` and a hidden XDG autostart entry so the app's
Launch at login toggle cannot create a second login launcher. `hex-model.service`
installs the selected model if needed. Nix compiles Hex from the upstream `dev`
branch with upstream's own `nix/package.nix`, through the `hex` flake input, on
both Arch and NixOS, including matching Mesa Vulkan drivers. The CLI and desktop
launcher use that same Nix package. `nix flake update` advances the input;
activate Home Manager after updating it to install a newer commit. On Arch,
restart `hex.service` after activation to use the new build immediately. Hex
does not replace the Nix-owned executable itself.

Chezmoi tracks `~/.config/hex/portable-settings.json`, captured from the current
preferences with `hex-settings capture`. The bundle selects Cohere Transcribe,
English transcription and UI, Meta+Space dictation, Ctrl+Alt+V paste-last,
toggle recording, the current Labs switches and five-minute idle unloading.
T3's portable settings also select Cohere and English. Both applications use the
same checksum-verified Q8_0 model: Home Manager links T3's model cache entry to
Hex's downloaded file. There is one 2.41 GB download per machine, outside Git and
the Nix store. Loading it in both apps can still use separate RAM/GPU memory.
The allowlist in `pkgs/host-tools/src/hex-settings-allowlist.json` includes
shortcuts, output modes, rewrite prompts and vocabulary. Review personal text
in those preferences before saving it to Git.

Microphone names, local folders, keyboard input-source IDs, model recents,
calendar identifiers, capture routing and migration state stay on each device.
Credentials, portal tokens, recordings, history and model downloads never enter
the bundle. Do not add `~/.local/share/hex` to chezmoi.

`chezmoi re-add` captures preferences before saving the portable file. Apply
merges bundle changes without replacing private fields; Hex reloads the file
while idle. Local-only edits remain untouched until capture. Conflicting edits
stop sync: choose `hex-settings capture` for live settings or
`hex-settings sync --force-apply` for the bundle, then re-add after capture.
The helper keeps a baseline and the last overwritten settings file, mode 0600,
under `~/.local/state/hex-settings`. It has no background watcher.

```sh
chezmoi re-add ~/.config/hex/portable-settings.json
hex-settings sync --dry-run
```

Chezmoi auto-commits and pushes; review unrelated staged changes before re-add.
On a new workstation, apply the portable file and chezmoi hook configuration,
then activate Home Manager. Portal approvals and microphone selection remain
device-local.

### Workstation memory

Main and laptop share `modules/workstation-memory.nix` on NixOS. It sets zstd
zram to twice physical RAM in logical capacity, with priority 100, swappiness
150 and watermark scale 125. Zram allocates physical RAM as needed; the logical
limit does not reserve that amount. Predator keeps its existing server defaults.

On Arch, generate and install the same policy without switching Home Manager:

```sh
mkdir -p ~/.local/state/workstation-memory
nix build .#workstation-memory-config --out-link ~/.local/state/workstation-memory/config
sudo install -Dm644 ~/.local/state/workstation-memory/config/etc/systemd/zram-generator.conf /etc/systemd/zram-generator.conf
sudo install -Dm644 ~/.local/state/workstation-memory/config/etc/sysctl.d/99-swappiness.conf /etc/sysctl.d/99-swappiness.conf
sudo sysctl --load=/etc/sysctl.d/99-swappiness.conf
```

Sysctl changes apply immediately. Reboot to apply a changed zram capacity;
resetting an active device would require moving its swapped pages elsewhere.
Files under `dotfiles/system/main/` are captured system backups, not the policy
source.

### Bootvine boot display

All NixOS host profiles enable the pinned upstream Bootvine module for the
initrd, normal boot and shutdown. Rebuild the system profile to apply it.
Predator's TPM policies and recovery SSH are unchanged.

On main and laptop running Arch, pacman owns Bootvine and its system units:

```sh
sudo pacman -S --needed bootvine
sudo systemctl enable bootvine.service bootvine-shutdown.service
```

Do not start the units manually: they take a virtual terminal. Enabling them
prepares the next boot and shutdown without interrupting the desktop.

Laptop's generated `arch/laptop-boot.nix` configuration adds `sd-bootvine` to
its existing systemd initramfs. After installing the package, apply and verify
the signed UKIs with the refresh command below. Main retains its udev-based
initramfs, so Bootvine starts after switch-root there. Neither machine needs
changes to its kernel command line or disk-unlock policy.

### Laptop authenticated boot (Arch)

`arch/laptop-boot.nix` supplies the root-owned mkinitcpio presets, UKI signing
configuration, embedded command line and systemd-boot defaults. Home Manager
exposes the generated source at `~/.local/share/arch-uki`. Pacman owns mkinitcpio,
ukify and the kernels; its existing hooks rebuild and sign each UKI on updates.
The signing keys stay on the encrypted root filesystem, outside the Nix store.
The PCR signing key uses RSA-2048, supported by laptop's Pluton TPM. The
refresh command tests loading the public key into the TPM before rebuilding images.

Apply changes and verify each generated image with:

```sh
sudo /usr/local/libexec/host-tools arch-uki ~/.local/share/arch-uki
```

The policy pins Secure Boot state through PCR 7 and accepts signed PCR 11 values
only for the `enter-initrd` phase with policy reference `initrd`. Kernel updates
receive new signatures from the same PCR signing key and do not require
re-enrollment. The passphrase slot remains available for recovery.

The refresh command uses the generated manifest to locate installed kernels,
checks the existing signing authority, rebuilds the UKIs and verifies their
Secure Boot signatures before selecting the default. It preserves TPM
enrollment and recovery credentials. CachyOS, stock Linux, its fallback UKI and
Linux 6.12 LTS remain available as signed boot entries.

`bootctl --variables=no list` shows the current on-disk entries. Plain
`bootctl list` can retain removed entries as `reported/absent` from the volatile
EFI inventory until the next normal boot refreshes it.

### Predator authenticated boot

Lanzaboote verifies signed boot images and measures their kernel, initramfs and
command line into SHA-256 PCR 11. All nine LUKS volumes on six physical disks
require post-separator SHA-256 PCR 7 plus signed PCR 11: root at `enter-initrd`, data at
`enter-initrd:leave-initrd`, with separate signing authorities. `sysinit` waits
for the bounded data-unlock attempts before closing their authorization window.

Normal NixOS rebuilds automatically provision recovery, sign image companions
and restore the previous default if installation fails. The public companions
carry signatures into initrd without embedding disk keys. Updates need no disk
re-enrollment. Nightly Nix GC normally preserves three signed boot entries: the
current generation, the system last booted, and a separate checkpoint at least seven days
old. It keeps one younger profile generation as the next checkpoint so that
frequent updates cannot prevent the checkpoint from advancing. When the
current system is also the last booted, the next checkpoint can fill the spare
boot slot. Normal installs keep at most five generations in the boot menu,
including the new system, the previous default, the last booted system and the
checkpoint (or its oldest candidate). They leave profile history for nightly
pruning, which waits for a separate seven-day checkpoint and retains an extra
pinned default when necessary. Both operations prepare and verify entries off
the EFI partition. They publish payloads and TPM credentials before their boot
images, then retire obsolete images and payloads before any profile links.
Both defer while a one-shot boot is armed. Use `predator-boot switch` for manual
activation so the profile and boot menu cannot change during pruning. When
setting a default or one-shot entry from the running system, take the same
boot lock, for example:

```sh
sudo flock /var/lib/predator-boot/install.lock bootctl set-oneshot "$entry_id"
```

Use the lock for `bootctl set-default` and `systemctl reboot --boot-loader-entry`
as well. Predator's nightly GC prunes system profile generations; manage
history for other Nix profiles separately. Deleting old boot files does not
revoke previously issued image signatures.

Preserve `/var/lib/predator-boot` and `/var/lib/sbctl` during reinstallation.
Private keys stay on encrypted root and in the encrypted recovery backup,
outside Git and the Nix store. LUKS headers contain TPM-sealed unlock credentials;
mounted volume keys remain in RAM. After a normal reboot, run
`sudo predator-boot audit` to verify unlocks and late-phase rejection.

#### Recovery

The console accepts the LUKS recovery passphrase even without a working TPM.
Initrd SSH on `192.168.1.19:2223` uses a TPM-sealed identity released only in the
authorized initrd phase. Only ciphertext enters the ESP; the runtime key and SSH
sessions are removed at switch-root. An unseal failure leaves console recovery
available.

Main and laptop keys are authorized; SSH password login is disabled. Connect
using the pin in `hosts/predator/recovery-known-hosts`:

```sh
ssh -o StrictHostKeyChecking=yes \
  -o IdentitiesOnly=yes -i "$HOME/.ssh/id_mldsa44_ed25519" \
  -o GlobalKnownHostsFile=/dev/null \
  -o UserKnownHostsFile="$HOME/dev/dotfiles/hosts/predator/recovery-known-hosts" \
  -p 2223 root@192.168.1.19
```

Then run `systemd-tty-ask-password-agent --query` to answer the unlock prompt.
Secure Boot key or PCR-bank changes may require fresh disk enrollment and
recovery-credential sealing.

Arch's root-owned maintenance is installed separately on both workstations:

```sh
sudo python3 arch/maintenance/apply.py
```

On the Arch Btrfs workstations, `/nix` and `/var/lib/docker` mount from separate
`@nix` and `@docker` subvolumes, keeping their churn out of Timeshift root snapshots.

The installer preserves machine-specific Nix and Timeshift settings. It schedules
daily Nix GC with 7-day generation retention, two weekly and one monthly
Timeshift snapshot plus two pre-upgrade snapshots, a 1 GiB journal cap, old Docker
builder cache pruning, and a daily Btrfs space check. When `fail2ban` is installed, the
installer also enables its SSH jail: three failed logins ban an address for a
minute, then five, ten, twenty minutes for repeat offenders, doubling up to a
week, and the LAN is trusted. Arch
uses btrfs-progs' monthly scrub timer and its own space-check unit. Home
Manager turns on the kernel's dynamic and periodic data reclaim for every
mounted Btrfs (`/etc/tmpfiles.d/btrfs-reclaim.conf`), which compacts mostly
empty block groups when unallocated space falls below about ten data chunks,
so no scheduled balance runs.
The desktop Home Manager profile caps the kache build cache at 150 GiB. NixOS
uses the equivalent shared Nix GC, journal and fail2ban settings, and the
desktops trim their encrypted SSDs weekly.

On Arch, `modules/home/arch-package-cache.nix` configures the native weekly
`paccache.timer` to keep the newest cached version of each package. Home Manager
activation requires `pacman-contrib` and passwordless sudo to install its root
service drop-in and enable the timer on main and laptop. It does not uninstall
packages or prune Paru's build directories. Run `sudo systemctl start
paccache.service` to clean the cache immediately; older cached versions will no
longer be available for offline downgrades.

On Arch, Home Manager also prunes the user's Nix profiles daily with the same
7-day retention; the root timer cannot prune profiles in the user's XDG state
directory. Active profiles and their dependencies stay rooted, including main's
GGUF model. Builds can also trigger GC below 10 GiB free, targeting 20 GiB free.

## Android wireless debugging

`adb-wireless.service` starts at login on the workstations. It subscribes to ADB's
device-change notifications and reconnects each configured phone (`188b31ee` on
every workstation, plus the FP3 `A20AAFYS0202` on the laptop) using its current
IP and port from mDNS. While connected it re-checks mDNS every five seconds and
reads the device socket's local payload counters every minute, but otherwise
waits without running anything else. A disconnect wakes it immediately; while
disconnected it retries discovery every two seconds through ADB's local server at
`127.0.0.1:5037`.
ADB's native auto-connect handles new announcements. The service starts the server
if it exits and logs state changes and connection errors to the user journal.
It waits up to 90 seconds for a default route before starting: the ADB server
binds its mDNS responder to the interfaces that exist when it starts, so a login
that beats the Wi-Fi lease would otherwise leave discovery dead until restart.
That server also serves USB phones and every other ADB client, so stopping or
restarting the unit ends only the watcher (`KillMode=process`). To restart the
server itself, run `adb kill-server`; the watcher starts a new one.
ADB enables `SO_KEEPALIVE` with a one-second idle and probe interval on each
device socket, so each connected phone is woken once a second while a transport
is open. The watcher holds that connection only while it is wanted. It drops a
transport once its phone has stopped advertising for fifteen seconds and has
stopped acknowledging those probes (`lastack` in `ss`). Discovery alone is not
enough: multicast between Wi-Fi clients is unreliable, and the laptop's ADB
server loses a phone that main still sees for minutes to hours. A transport
kept without an advertisement is logged as such. Only mDNS gives a transport's
address, so the watcher notes each one it holds in
`$XDG_RUNTIME_DIR/adb-watch/<serial>`. A restarted watcher takes that transport
up again if the phone is unadvertised but still answers there. A connected,
unadvertised phone with no such note is logged as unwatched until it advertises
again.

A phone that advertises nothing and has no transport is dialled at the noted
address: first when the fifteen seconds end, then after one minute, doubling up
to every 15 minutes. That reconnects a phone whose connection dropped while it
stayed on Wi-Fi, such as after the workstation resumes from suspend, without
waiting for discovery. It cannot reach a phone that rejoined Wi-Fi or had
Wireless debugging toggled, because either one moves the port; only a new
advertisement gives the new one. A transport dialled this way is named after
its address, and the watcher drops it for the advertised name once ADB's
auto-connect adds that. After this host turns Wireless debugging off, the note
is removed and nothing is dialled.

The workstations share the phone's idle shutdown. When a sample shows payload
traffic, the watcher updates `/data/local/tmp/adb-wireless/<hostname>` on the
phone, at most every 30 minutes while the phone stays in use, and leaves that
write out of its own accounting. Keepalive probes carry no payload, so they never
count as use; the counters come from `ss`, which is why the unit's PATH carries
`iproute2`.

Android build tools (Gradle's Android plugin, Android Studio, Flutter) read the
property list of every phone the ADB server lists, including phones a build does
not target, so builds for a USB phone used to keep Wireless debugging on
indefinitely. Each marker command also prints the size of `getprop`'s output. A
sample in which the workstation sent at most 512 bytes per read and received
one to four property lists, each within 2% of that size, is logged as a
build-tool read and is not use. Everything else still counts, and so does every
change until the phone has reported a list of at least 16 KB. A sample that
finds the socket moving is read again a second later, so a read in flight is
not split in two.

Once a watcher has seen no traffic for three hours
(`services.adb-wireless.idleMinutes`), it reads all workstations' marker ages on
the phone's clock. Its own marker also recovers the idle history after a daemon
restart or workstation reboot, without starting another three-hour window.
Reconnecting only resets the socket counters, not the idle deadline, and suspend
counts toward the deadline. A marker younger than the limit plus those 30 minutes
keeps Wireless debugging on until it ages out; otherwise the watcher records the
closing listener and runs
`settings put global adb_wifi_enabled 0`, which turns Wireless debugging off
and ends every connection. A host that is offline or whose watcher stopped
simply leaves its marker ageing. Use from a host whose watcher is not running is
not recorded. Shutdown comes three to four hours after the last use from any
workstation. An empty history starts and records a new idle window. After an
automatic shutdown, a new Android listener retires the previous session's markers,
including any another watcher wrote during shutdown. An ordinary port change or
TCP reconnect without a closing session preserves history. Manually toggling
debugging without an automatic shutdown also preserves the previous idle history.
While all hosts are idle the phone sees only one marker read at startup and at
each deadline. If the
markers cannot be read or the shutdown fails,
Wireless debugging stays on and the watcher asks again after 15 minutes.
Enabling Wireless debugging again on the phone itself, from a Quick Settings tile
or Developer options, makes it advertise and the watchers reconnect within
seconds.

Each marker contains JSON with the latest detected activity: the watched serial
and IP:port, detection time on the workstation, sampling interval, and previous,
current and delta TCP byte counters, including retransmissions. It also records
the publication time on the phone, so a delayed marker write is distinguishable
from new traffic. The reason is `payload_changed`, `counters_decreased`,
`unknown_baseline` or `new_session` (initialization, not detected traffic). The
journal logs each detected change, each discounted build-tool read and each
successful marker publication. Only the
watched device's socket counts; USB phones and local connections to the shared
ADB server do not.

These counters cannot identify a shell command, an app or intentional use, so
`command` is explicitly `null`. This is a traffic trace, not a command audit.
Markers replace the previous record rather than growing indefinitely; the
journal retains earlier detections. Marker modification times still coordinate
shutdown, and tracing adds no phone polling or extra marker writes. Reading a
marker with `adb shell cat` is itself ADB activity.

On Arch it uses Android Studio's SDK at
`~/.local/share/android/sdk/platform-tools/adb`; NixOS uses `android-tools`.
Pair each workstation once through Android's **Wireless debugging → Pair device
with pairing code**, then run `adb pair IP:PAIRING_PORT`. Keep Wireless debugging
enabled and the phone on a LAN where mDNS reaches the workstation. If Android
turns Wireless debugging off, enable it again on the phone. The service cannot
turn it on remotely after losing ADB access.

After applying Home Manager on Arch, start the service for the current login:

```sh
systemctl --user start adb-wireless.service
journalctl --user -u adb-wireless.service -f
adb devices -l
```

`adb-status` (`host-tools adb-status`, linked into `~/.local/bin` by Home
Manager) prints what the watcher last saw of each phone: its
connection, the earliest time Wireless debugging can turn off, the last use
this host counted, the newest use recorded on the phone by any workstation and
the build-tool reads it ignored. It reads the status files the watcher keeps in
`$XDG_RUNTIME_DIR/adb-watch/<serial>.json` and never contacts the phone;
`--json` prints them as they are. The shutdown time is a lower bound: it comes
from the markers this watcher has read, and another workstation's later use
moves it without this host knowing until its own deadline.

Stop `adb-wireless.service` before intentionally disconnecting a watched phone,
otherwise it reconnects when ADB reports the disconnect. Watched serials default
in `modules/home/adb-wireless.nix`; a host adds phones it is paired with, as the
laptop does for the FP3.

## Workstation build memory

`workstation-oom-protect.service` runs the root-owned `host-tools oom-protect`
process policy on the desktops. Every 250 ms it sets `oom_score_adj=-900` for
mirsella's Rio and WezTerm executables. They remain eligible for kernel
OOM killing, but are strongly deprioritized. Agent servers such as OpenCode and
T3 keep the default score. Compilers and WASM build tools get
`+800`; Cargo gets `+500`. The kernel considers memory usage along with these
adjustments, so they express a preference rather than a strict kill order.
While it runs, the policy publishes `300` in `/run/oom-protect/long-build-score`.
A build that takes hours to redo reads that file, sets the score on itself before
starting its tools, and the policy leaves it on its compilers, so another
session's short check is killed before a release's link step. Without the file
such a build changes nothing, so it behaves the same on hosts without the policy.
The policy uses executable names, so changing a thread's name does not change
its priority. Newly started processes receive the policy on the next scan.
A process that refuses the change, such as an anti-cheat game, keeps its score
and is logged once; the policy carries on with the others. The service never
hits a start limit: failed restarts back off to five minutes and keep trying.

Linux inherits OOM scores across fork and exec. The policy resets inherited
`-900` scores to `+200` when a child runs another executable, so browsers,
shells and build scripts do not retain their parent's protection. This reserves
`-900` for the listed interactive executables within this user's processes.
Home Manager sets
`OOMPolicy=continue` and `ManagedOOMPreference=avoid` on the Rio/WezTerm
application templates. An OOM-killed child must not stop the whole terminal;
oomd prefers other cgroups if monitoring is enabled.

On Arch, the maintenance installer installs the policy. To install just this
service after building `host-tools`, without running storage maintenance:

```sh
sudo env HOST_TOOLS_BINARY=/path/to/host-tools python3 arch/maintenance/apply.py --oom-only
```

Apply the Home Manager profile for the user-service drop-ins. On NixOS, the
desktop system rebuild installs both the process policy and the drop-ins.

The NixOS desktop module sets zstd zram's logical capacity to 100% of RAM and
`SwapUsedLimit=95%`. It leaves root, system and user-wide oomd monitoring disabled.
Main's current Arch installation has the same zram and oomd settings in `/etc`,
backed up under `dotfiles/system/main/` by `dotfiles/update-system-backup.sh`.
The 95% threshold is dormant because no cgroups are opted into oomd monitoring.
On NixOS, activate through the system rebuild, not standalone Home Manager.
Zram size changes on the current Arch installation take effect on reboot; avoid
draining a full swap device during builds.

## Checks

Use Git-backed flake references such as `.` or `.#host-tools` to exclude
`.agents-local/`. Local edits are included; new source files need `git add`, not
a commit. Avoid `path:`, which copies ignored build caches before source filters
run and can race with builds modifying them.

```sh
nix eval .#ci.drvPath --raw --no-update-lock-file
nix flake check . --no-build --no-update-lock-file
```

The first command materializes Hermes's filtered sources without building the
CI packages. It is needed on a cold store or after garbage collection because
`--no-build` makes the flake check read-only, while Hermes reads metadata from
those generated source paths during evaluation.

This evaluates all NixOS and Arch Home Manager profiles and checks host isolation,
service lifecycle rules, and Predator's boot/storage invariants. Run the executable
unlock-generator and Arch maintenance tests with:

```sh
nix build .#checks.x86_64-linux.data-unlock .#checks.x86_64-linux.arch-maintenance --no-link
```

These tests use generated units and disposable files; they do not activate a system.

## OpenCode extensions

The bootstrap seeds the latest OpenCode v2 on first install. T3 and the CLI
updater own subsequent releases.
Its service runs `~/.local/bin/opencode` on Arch and NixOS.
The native service records its runtime URL, PID and generated password in
`~/.local/state/opencode/service.json` and uses the fixed Basic username
`opencode`; `~/.config/opencode/service.json` remains a fallback.
The idle watchdog reads each server's credential from its environment or the
native service state and monitors only `opencode serve` processes that expose
the v2 API.

The shared `opencode.service` on port 14096 is retired. The CLI and T3
use their own or the lazily started background service.
The Nushell `oc`/`occ` shortcuts use that discovery; `opencode-plugin-update`
uses the native package updater.

Chezmoi owns native `opencode.jsonc` and global `cli.json`. The server config
uses `plugins`, native MCP/permission/provider shapes, and Sleev provider
headers beside `settings.baseURL` for `openai`. The `opencode`
provider connects directly because its free tier rejects gateway traffic.
OpenCode's `claude-agent` provider uses the Claude Code login and its own
`settings.baseURL` for Sleev. Connect `claude-agent` in OpenCode on each
machine. On workstations, the `anthropic-grant` provider spends the monthly
Claude Platform promotional credit. Its key is the SOPS secret
`anthropic_grant_api_key`, which Home Manager installs at
`~/.config/opencode/anthropic-grant-key`, outside every process environment:
the grant rejects Claude Code traffic, so Claude Code must stay on the
subscription. The provider offers
Opus 5.5 and Sonnet 5.5 (not Fable, for cost) for sessions you put on it by
name, such as reviews. The built-in `anthropic` provider stays denied because
it exposes the whole model catalog. T3 writes titles and commit messages with
`claude-agent/haiku`. Sleev's v2 setup leaves automatic compaction at its default.
Terminal plugins use absolute file URLs because native CLI plugin paths resolve
from the working directory.
Runtime TUI preference changes write to `cli.json`; save them in its chezmoi
source too. Native keybindings apply apart from Ctrl-Alt-W for workspaces:
Ctrl-O opens recent sessions/projects, Ctrl-Alt-U/D scroll half a page, and
F2/Shift-F2 cycle recent models.

OpenCode v2 installs Browser MCP, Computer Use MCP, Context7 Broker, and Queue
from their published npm packages. Bare package names install the current
release on first use; run `opencode-plugin-update` to update them afterward.
Home Manager pins Browser MCP and Computer Use MCP in
`dotfiles/private_dot_config/agent-tools/mcp.json`. It supplies the Computer Use
MCP server and skill to Claude Code. The Browser MCP package at
`~/.local/share/browser-mcp/current` supplies Claude Code's MCP, hook and skill
and serves as the source for Codex's local `browser-mcp` marketplace, on the
workstations only. Predator has no browser and no Codex or OpenCode. A fresh
setup needs no development checkout or compiler to start either MCP.

Codex records hook trust per plugin content, so the Codex config template stores
the pinned release's content hash next to each Browser MCP hook. The Nix build
recomputes it with `host-tools codex-plugin-hash` and fails on a mismatch. To
move to a new release, update `version` and `npmIntegrity`, build Home Manager,
copy the expected hash from the error into `codexContentHash`, then activate and
run `chezmoi apply`. Its `codex-browser-plugin` script reinstalls the plugin
whenever the pin changes; Codex does not refresh local plugins by itself.

Claude Code starts Context7 Broker from the Home Manager package. Both clients
use the same local account configuration. In Codex, Computer Use installs from
its Git marketplace at `release/latest`. Update it with:

```bash
codex plugin marketplace upgrade
codex plugin add computer-use@computer-use-mcp
```

These commands populate Codex's writable plugin cache; enabling a plugin in
`config.toml` alone does not install it. Start a new Codex session afterward.
Home Manager selects the Chromium executable through
`environment.d/50-opencode.conf`.

Both MCPs start their own backends on demand. Computer Use's background desktop
starts a private Wayland compositor, D-Bus, PipeWire, portals and AT-SPI from its
package closure, using Mesa software rendering for the private compositor.
Foreground control uses the logged-in Plasma Wayland session;
run `computer-use-mcp init` there to approve portal access. `computer-use-mcp doctor`
checks prerequisites without requesting access or proving capture and input.

The retained extensions include Git diff handling: `git-no-ext-diff` adds
`--no-ext-diff` to agent `git diff` and `git show` calls, because the global
`diff.external = difft` otherwise prints difftastic's side-by-side view instead
of a patch. Native delegation owns subagent model choice, child validation,
nesting limits, completion notifications and model changes. The old forced
routing, `/subagents` picker, saved modes, model pinning and subagent
model-selection policy are retired. The shared orchestration skill still
describes the delegation workflow.

Commands inherit the selected model. Native recovery replaces custom retry/subagent
watchdog extensions; native terminal theme detection selects Rose Pine's light
or dark palette. All native model variants remain available. The separate Rust
idle watchdog uses the v2 server API, ignores TUI and `--standalone` clients, and
scopes pending forms and permission requests by `location[directory]`. Its
terminal dashboard keeps the status header fixed and scrolls a long session list
with the arrow keys or `j`/`k`, PgUp/PgDn, and Home/End; `q` exits. It lists
running and waiting sessions plus sessions that were active earlier in the
current watch, so old idle history does not fill the table.

`pkgs/opencode-extensions` owns the local server plugins and their tests.
Its Nix build bundles dependencies with a locked toolchain. Home Manager installs the compiled files; chezmoi owns the JSON
settings. Build and test the extensions and the compiled idle watchdogs with:

```sh
nix build .#opencode-extensions .#idle-watchdog --no-link
```

On Arch, activate Home Manager before applying updated TUI settings. On NixOS,
rebuild the system instead. Restart OpenCode to load the compiled plugins. The
shared `pkgs/idle-watchdog` Cargo project builds both watchdog commands and no
longer compiles itself on invocation.

The `opencode-idle-watchdog` command watches OpenCode's v2 server API. The
`t3-idle-watchdog` command in the same package waits on T3 Code's local orchestration shell
API. It discovers the running `t3 serve` process and active CLI, issues a
read-only bearer token with a configurable TTL (12h by default), and excludes a
thread with `--ignore-thread` or a `T3CODE_THREAD_ID`/`T3_THREAD_ID` supplied by
the launcher. Issued tokens are cached with mode 0600 at
`~/.cache/t3-idle-watchdog/token.json` and reused until five minutes before
expiry, so restarts avoid the T3 CLI; delete that file to force a fresh token.
Tokens are not revoked on normal exit and expire with their TTL. T3 does not
currently set a thread ID for shell commands, so pass
`--ignore-thread <thread-id>` when launching it from inside a T3 thread. Pending
questions, permissions and thread waits are shown as waiting without blocking
idle; queued, running and background work block. Pull-request watch monitors are
treated as external waits, so they do not keep the watchdog from suspending. Use
`--once` to print the current classification without waiting; it exits 0 when
idle, 2 when blocked, and 1 on errors. By default an unavailable API blocks
forever; `--stuck-after SECONDS` drops only transport failures after that delay;
all other errors remain blocking. Home Manager installs
both watchdog commands under `~/.local/bin`.

### Direct app MCPs

`dotfiles/private_dot_config/agent-tools/mcp.json` lists the app MCPs used by
OpenCode, Codex and Claude Code on the workstations and Hermes on laptop and
Predator. Home Manager
installs one launcher, `~/.local/bin/agent-mcp <target>`, which starts the
selected server over stdio. Fly, Slack and Notion run locally; Linear, PostHog,
PlanetScale, Resend and Google Workspace connect directly to their vendor MCPs
through `mcp-remote`. Predator's Hermes calls the same launcher from the Nix
store. All clients use the `slack` server name.

On the workstations, OpenCode connects to these apps, Browser (`browser`),
Computer Use (`computer_use`), and Context7 (`context7-broker`) on demand.
Call `tools.mcp.open({ server: "linear" })` in Code Mode, then use the
server's tools on the next step. Connections last until disconnected in
`/mcps` or the workspace is unloaded. URL-backed app connectors can share a
connection across workspaces in the same OpenCode process when they negotiate
MCP protocol `2026-07-28`.

Gmail, Calendar, Docs, Drive, Sheets and Notion have separate `-personal` and
`-voxride` servers. Chat, People, Slides and Tasks are configured but disabled
for both Google accounts.
Workspace asks before an agent reads external data. The Google bridges answer
that question with `ALLOW_TOOL_ALWAYS`, so Google remembers the approval for
each tool. Without this, OpenCode waits forever on a prompt that it never shows.
The bridges use `--protocol auto` so that clients on older MCP versions that
declare elicitation get the same approval flow. Older clients without
elicitation still get results with content omitted under
`DATA_PROTECTION_POLICY`.
Both PostHog connections use CLI mode: `exec` discovers and runs commands on
demand. `posthog` uses the Le Média Positif key; `posthog-voxride` uses a
separate OAuth grant per host, scoped to Mighty Minions. The bridge keeps its
rotating token in private state under `~/.local/state/agent-mcp/posthog-voxride/`.
Authorize each host separately rather than copying its OAuth state.
OpenCode starts Linear and PostHog with compact guidance. Each exposes
`dotfiles_mcp_guidance` in Code Mode to read the original startup instructions;
PostHog also accepts `section: "exec"` for the original command schema.

For Slack attachments, stage the file in `~/.local/share/agent-mcp/slack-uploads/`
and pass its absolute path to `file_upload`. Set `initial_comment` to send
the caption and attachment together. The Slack user grant needs `files:write`.

`secrets/agent-mcp.json` supplies the shared SOPS/age credentials for main,
laptop and Predator. Launchers read private runtime files; credential values
stay out of client configuration and the Nix store. Google uses agent-enabled Desktop
OAuth clients and refreshes access tokens locally. Notion's internal connection
can access only the pages explicitly shared with it. PlanetScale uses its
Insights-only MCP with a read-only service token scoped to `voxride/mightyminions`.

To renew a shared credential, replace its entry in `secrets/agent-mcp.json` with SOPS,
activate the host configuration and reconnect the affected MCP. The Fly org
token expires after one year. For Google, renew the offline grant for the same
account using an [agent-enabled Desktop OAuth client](https://developers.google.com/workspace/guides/configure-mcp-servers).
The SOPS entry is a JSON string containing `client_id`, `client_secret`,
`refresh_token`, and `token_endpoint_auth_method` set to `client_secret_post`.
For PlanetScale, issue a new
[service token](https://planetscale.com/docs/mcp/service-token) before expiration
and store only its bearer value, without the token ID.

Google's [Workspace MCP security requirements](https://developers.google.com/workspace/guides/configure-mcp-security)
include screening requests and responses for prompt injection. The launchers
do not configure Model Armor or a separate screening service. Some Workspace
write tools also require interactive approval from the MCP client.

### Workstation-local Sleev control service

The `offline-proxy` directory of the private `mirsella/sleev-offline` repo is
imported as a `git+ssh` input and fetched from GitHub, so no local clone is
needed to build. The lock records the revision. CI cannot authenticate to that
private repo, so the workflow overrides the input with the no-op module in
`.github/sleev-offline-stub`.
Home Manager installs `sleev-offline-control.service` on `127.0.0.1:18911`
without logging request bodies. A switch starts it through `sd-switch`, like
any other user unit.

`mode = "forward"` keeps the stub in the gateway's path but sends each control
sync on to `api.sleev.ai` after renaming every tracked model to
`opencode-go/deepseek-v4.1-flash`, which matches none of Sleev's premium rules.
Request, token and savings analytics still reach the sleev.ai dashboard, while
nothing counts as a premium request. The dashboard's per-model breakdown shows
only the rewritten name. `mode = "offline"` answers locally and sends Sleev
nothing at all.

The installer-owned `sleeve-gateway.service` must already exist. Its Home
Manager drop-in takes effect on the next gateway start, so restart that unit
after a switch that changes the module:
`systemctl --user restart sleeve-gateway`. The wrapper reads
the installer's `ExecStart` and derives a private gateway config with the
local control URL, leaving the original config intact. The drop-in also sets
`Restart=always`: the gateway exited 0 when the laptop's disk filled, and the
installer's `Restart=on-failure` left it stopped.

Check `systemctl --user status sleev-offline-control` and
`curl -fsS http://127.0.0.1:17321/__sleev_local/health`. See the
`offline-proxy/README.md` in the `sleev-offline` repo for configuration and
rollback.

## Agent prompts

OpenCode's skills are the canonical prompts: `~/.config/opencode/skills/*/SKILL.md`,
tracked under `dotfiles/private_dot_config/opencode/skills/`. Edit the live skill
files and save them with `chezmoi re-add` after reviewing the shared repository.

Home Manager links `~/.agents/skills` to the editable OpenCode skills for Codex
and Hermes. [Codex discovers user skills through that directory](https://developers.openai.com/codex/skills).
Changes are visible through the link without copying files or running a sync
command. Restart agents when their loaded skill lists need refreshing.

OpenCode's `compact-skill-catalog` plugin shortens the bundled `opencode` and
`report` descriptions. It leaves skill bodies, explicit `@skill-id` loading,
and project overrides intact.

The old commands have migrated to skills; `commitdiff` and `autocommit` are
retired. Home Manager owns the shared link, and chezmoi ignores it. Codex's
built-in skills remain managed by Codex.

## leanrea reverse engineering

The workstation Home Manager profiles install
[leanrea](https://github.com/aicodeking/leanrea) on Arch and NixOS. It is a single
skill that drives local CLI tools. `pkgs/leanrea` pins the upstream skill,
shortens its startup description, and updates its install hints for Nix.

Home Manager installs the skill at `~/.config/opencode/skills/leanrea`; the shared
`~/.agents/skills` link exposes it to Codex on the workstations. `modules/home/reverse-engineering.nix`
also installs the Linux-side toolchain: Ghidra, jadx, apktool, radare2, binwalk,
unblob, WABT, tshark, asar, electron-fuses, ilspycmd, cargo-audit, checksec,
Frida, Android tools, binutils, Go, SQLite, ripgrep and archivers. The host-aware
chezmoi `opencode.jsonc` template no longer registers an MCP server for reverse
engineering; Home Manager does not generate `opencode.json`.

For native pseudocode, `leanrea-decompile <binary> <function>` runs headless
Ghidra and prints one function as C-like pseudocode. Use a qualified symbol
name or a `0x`-prefixed Ghidra entry address to disambiguate. For Hermes bytecode
use `hbc-decompiler <bundle> <output.js>`. Flutter's Blutter is not bundled: it
needs a build matched to the target's Dart version.

After changing the service PATH, reload the user unit configuration and restart
T3 when its threads are idle so newly launched agents inherit it.

Apply `homeConfigurations.main` or `homeConfigurations.laptop` on Arch. On NixOS,
use the system rebuild command above. Update this flake to change the installation;
do not install this toolchain with brew, npm, dotnet tool or cargo.

## Proton Pass CLI login

`pass-cli` keeps its local encryption key in a file next to its session
(`PROTON_PASS_KEY_PROVIDER=fs`), under `~/.local/share/proton-pass-cli/fs`
(`PROTON_PASS_SESSION_DIR`). It works over SSH and from services started before a
desktop login, which a KWallet or GNOME Keyring key cannot. Predator and the laptop
are fully encrypted; main's disk is not, so its key is readable from the disk itself.

A wrapper sets both, so every caller gets them without loading a shell config:
one-off `ssh host 'pass-cli info'` commands, T3 agents, Hermes and boot services.
It forces the fs provider and fills in that directory unless the caller sets its
own. On NixOS it is the Home Manager `pass-cli` package; on Arch,
`arch/maintenance/apply.py` installs `arch/maintenance/pass-cli` as
`/usr/local/bin/pass-cli`, which Arch's default PATH finds before the pacman
binary in `/usr/bin`.
Predator's `hermes-secret-service.service` still unlocks the keyring for `gh` and
`protonmail-cli`.

To authenticate or recover a revoked session, run `pass-cli login` as `mirsella`
on that machine and open its URL in a browser. Check the login with `pass-cli info`.
The session survives reboots and the CLI handles token refresh; a scheduled
logout/login job is unnecessary.

Each device has its own login session and key. Keep the CLI's writable session
and database out of chezmoi and SOPS: refreshed credentials would diverge between
devices.

## Predator storage

`fast` is the separate 240 GB encrypted SSD. Four HDDs provide two LUKS-encrypted
RAIDZ1 pools:

- `tank` uses a roughly 750 GB section of each HDD: the Seagate 1 TB, Toshiba
  750 GB and two WD 1 TB drives. Nominal usable capacity is about 2.25 TB before
  ZFS overhead and reserved space. `tank/archive` mounts at `/srv/data/archive`.
- `tank/scratch` mounts at `/home/mirsella/dev/scratch` without a dataset quota.
  It is excluded from snapshots and backups. Sweep still manages its workspaces.
  When provisioning or restoring the mount, make the empty directory on
  the root filesystem `root:root` with mode `0555` before mounting. After
  `findmnt -n -o SOURCE -M /home/mirsella/dev/scratch` confirms `tank/scratch`,
  set the mounted directory's owner to `mirsella`. This makes builds fail
  rather than fill the root filesystem if `tank` is unavailable.
- `backups` uses the remaining roughly 250 GB sections of the three 1 TB HDDs.
  Nominal usable capacity is about 500 GB. `backups/data` mounts at `/srv/backup`,
  with `backups/data/recovery` mounted separately at `/srv/backup/recovery`.

Both pools remain available after any one physical HDD fails. They share three
HDDs, so the backup pool is independent of the SSD originals, not of the HDD
archive. When replacing a 1 TB HDD, recreate both encrypted partitions and
resilver its member in each pool. The 750 GB HDD belongs only to `tank`.

`hosts/predator/disks.nix` defines the physical drive identities shared by
boot, provisioning, unlocking and monitoring. `disko.nix` defines the data mount
layout consumed by the installed system without importing its formatter.
Native systemd crypttab units open data
disks in parallel by persistent disk ID. Only the OS disk unlocks in initrd;
data devices use bounded, noninteractive, optional unlocking. RAIDZ1 import can
continue when one HDD is missing. Pool discovery searches the decrypted
`/dev/mapper` names after unlocking. Shutdown unmounts datasets, exports pools
without force, then closes LUKS mappings; live configuration switches leave
imported pools running. All data mounts use `legacy` and `nofail`, so
data-disk failures leave the OS and SSH available. Data-dependent services require
their mounts and refuse the bare OS filesystem. Preserve
the policy authorities under `/var/lib/predator-boot` when reinstalling.
`disko.nix` is only for a fresh installation and formats the data SSD and all four HDDs.

SMART checks all six physical disks, runs daily short self-tests at noon and
weekly long tests on Sunday: SSDs and `tank3` at 13:00, `tank1` at 14:00,
`tank2` at 15:00 and `tank4` at 16:00.
Temperature emails start at 55 C for HDDs and 80 C for SSDs.
SMART sends warnings through Cloudflare Email Sending to
`mirsella@protonmail.com`. USB disks can reconnect
without stopping monitoring of the other disks. ZED emails device faults,
I/O errors, checksum errors and scrub failures using the same Cloudflare
Email Sending token as Nextcloud, Ente and Beszel. The kernel-journal watcher
also sends USB connection errors to Telegram.
All three pools receive a monthly scrub; Sanoid retains daily and weekly snapshots.
These snapshots and database dumps are on-machine backups, not off-machine copies.

`zfs-capacity-alerts` checks `/` and all three pools every five minutes. It emails
at 70% and 90% usage for `/`, and at 75% and 90% for each pool. Usage is
`used / (used + available)`: the root check excludes reserved free blocks as
`df` does, and pool figures include child datasets and snapshots.
Persistent alerts repeat daily; each alert level clears five percentage points
below its threshold. State is root-only under `/var/lib/zfs-capacity-alerts`.
The monitor never deletes data or changes retention.

A nightly restic backup copies `fast/data` and `fast/ncdata` from throwaway
`.zfs/snapshot/restic-backup` snapshots to `/srv/backup/restic` nightly at
23:50, keeping 7 daily, 8 weekly and 6 monthly snapshots; a monthly check reads
10% of the repository data. Every scheduled backup job pings a healthchecks.io
check on success. The overnight idle check waits for the backup jobs to finish.
`tank/archive` is not copied into the backup pool; its local Sanoid snapshots
provide version history on `tank` itself.

Predator's interactive `rm` sends files to `gtrash`; explicit native deletion
and noninteractive scripts retain their normal behavior. Nushell also supports
`rm --permanent`. Daily `gtrash-prune-mirsella` and `gtrash-prune-root` timers
permanently remove trash entries older than 30 days, based on deletion date.
Trash stays on the original filesystem. ZFS snapshots can retain trashed or
deleted blocks longer, so emptying Trash does not necessarily reclaim pool space.

`recovery-backup.service` runs on Sundays at 23:10 and retains 7 root-only
bundles in the separate `backups/data/recovery` dataset at `/srv/backup/recovery/`; `latest`
points to the newest complete bundle. Each
contains all nine current LUKS headers and UUIDs plus `system-secrets.tar` with
`/var/lib/predator-boot`, the SOPS SSH host identity and `/var/lib/sbctl`.
These archives contain private keys. Restore them as root with their original permissions.

`db-backup.service` publishes Nextcloud and Immich dumps and the Nextcloud
configuration under `/srv/backup/recovery/db/latest` at 23:00.
`ente-db-backup.service` saves the Ente dump and Museum configuration under
`/srv/backup/recovery/ente/latest` at 23:05. It emails failures through Cloudflare
Email Sending without blocking the other database backups. Each job atomically
publishes `latest` and retains 7 complete bundles. Ente's objects are in `fast/data`;
the database dump and the later restic snapshot are not a single recovery point.

Ente's PostgreSQL container reads `db_password` from SOPS when initializing a
fresh database. On an existing database, stop Museum, change the `ente` role
password using PostgreSQL's interactive `\password ente`, and update the SOPS
value to match before restarting Museum. Changing the SOPS value alone leaves
the database password unchanged.

SMART lifetime counters cannot generally be cleared. The post-cable baseline and
migration snapshot manifest are saved under
`/var/lib/storage-baselines/post-cable-20261003/` on Predator. Compare future
readings with these values to distinguish new errors from the drive's history.

## Predator Ente Photos

Use `https://ente.mirsella.mooo.com` both for the web gallery and as the custom
server endpoint in the Ente Photos app. On Android, tap the welcome screen seven
times to open Developer settings. Enter the bare URL without `/api`; clients
configured with the retired `ente-api` hostname must switch to this address.

## Predator power policy

Predator stays awake overnight and when idle. Closing the lid turns off its
local display without affecting services. The unused NVIDIA GPU can power down
independently while the server runs, and manual Wake-on-LAN remains available.

## Custom service programs

`pkgs/host-tools` contains the Rust implementations of our recurring host jobs.
Nix and systemd define their schedules, dependencies, users and permissions.
The subcommands cover storage alerts and mail, database and recovery backups,
Beszel and Nextcloud setup, lid display control, Ryzen power limits, Bluetooth
audio profiles, Btrfs headroom checks and manual Wake-on-LAN.

Build the Nix package with `nix build .#host-tools`. A native build for Arch
or Debian is also supported:

```sh
cargo build --release --locked --manifest-path pkgs/host-tools/Cargo.toml
sudo python3 arch/maintenance/apply.py
```

The installer uses `pkgs/host-tools/target/release/host-tools` by default. If Cargo
uses a custom target directory, pass its binary path as `HOST_TOOLS_BINARY` to
`sudo`.

The Arch installer copies that binary to `/usr/local/libexec/host-tools` for its
system units.

Tests for the recurring programs live in `pkgs/host-tools/src/tests.rs` and run
as part of the Nix package build. Python remains only in manual/one-time tools
and their tests; upstream application internals are managed by their packages.

## Laptop RyzenAdj recovery

`ryzenadj-laptop` maintains the laptop's existing limits on AC power in performance
mode. Each application selects `ryzenadj --max-performance` first, then writes the
custom power and temperature limits. This applies on startup, entry into AC
performance mode, readback drift and recovery retries, including after a profile
cycle. Limits are only written on AC power, so the last applied values stay in
place on battery until another platform profile reprograms them.

It samples every five seconds. A sample is suspicious only when the CPU is busy
(at least 60%, excluding I/O wait) while package power is at most 17 W and mean
CPU frequency is at most 1.8 GHz; an idle machine fails the busy check, so low
clocks and low power alone never start recovery. A core at or above 85 °C is
treated as thermal throttling rather than a stuck cap. Two consecutive suspicious
samples reapply RyzenAdj, and three reapply attempts five seconds apart are
followed by one balanced-to-performance cycle when the condition persists and the
ten-minute cooldown allows it.

Recovery requires a core temperature below 85°C and an APU skin reading below
50°C. CPU use excludes I/O wait; memory pressure does not veto recovery when the
CPUs are still busy. These checks are a heuristic for the observed low-power state,
not proof of a firmware fault. Recovery does not disable thermal protection or
raise the configured limits.

Profile cycles have a ten-minute cooldown, saved in the service's state directory
so restarting the service cannot bypass it. Once the recovery commands finish,
the watcher observes for up to three minutes. Five seconds at or above 20 W counts
as recovery even if CPU use falls; high clocks alone count only while CPU use is
at least 60%. An unsuccessful or inconclusive attempt does not disable monitoring
or future recovery. Another sustained low-power episode can trigger an attempt
after the cooldown expires. If the charger or selected profile changes during
recovery, the watcher aborts rather than forcing performance mode.
If returning from balanced to performance fails, it retries that step every five
seconds while the charger and profile checks still permit it.

Read recovery decisions with `journalctl --user -u ryzenadj-laptop` on Arch, or
`journalctl -u ryzenadj-laptop` on NixOS. While a busy CPU is stuck at low power
and clocks, the watcher logs temperatures, recovery state and remaining cooldown
at most once per minute, even when recovery is blocked. Episode start and sustained
recovery are logged separately from command completion, including delayed recovery
after the verification window. These observations do not prove the commands caused
the recovery.

## Main's fan configuration

Main runs one Rust daemon, `host-tools fan-control run`, under
`fancontrol.service`. It reads Ryzen die temperature, AMD GPU edge temperature
and fan feedback directly from hwmon every second. The same process follows
power-profile changes and resume events over D-Bus. Profile changes update the
curve without restarting or reinitializing PWM; resume rediscovers sensor paths
and restores manual control. No Bash controller, GPU helper process or separate
profile watcher is involved.

`hosts/main/fan-control.json` defines the four controlled channels. Three
readings are averaged; a raw CPU or GPU reading at its upper threshold bypasses
averaging and immediately requests maximum cooling. Reloading clears the history.

The CPU group stops below its threshold. `start_hysteresis` adds 3°C before
stopped fans start again; spinning fans stay on until the stop threshold.
The minimum spinning duty is 20%, with a nonblocking 30% start kick for one second.

- Power Saver stops at 75°C, starts at 78°C and reaches its 70% cap at 90°C.
- Balanced stops at 65°C, starts at 68°C and reaches 100% at 85°C.
- Performance stops at 65°C, starts at 68°C and reaches 100% at 80°C.

Power Saver caps every channel at 70%, including the emergency response. In
that profile power-profiles-daemon already disables CPU boost (3.4 GHz base
clock, about 96 W package at full load), which keeps the die near 62°C with the
CPU fans stopped. Lower clock caps were measured and rejected: 2.8 GHz still
draws 88 W and 2.2 GHz 82 W, because the I/O die's share is fixed. At 90°C the
CPU throttles itself, so the lower cap costs speed, not safety.

`case_fans.channels` retains a 30% minimum. These channels follow whichever
requests more airflow: the CPU curve or GPU edge temperature, rising from 30%
at 50°C to the profile's maximum at 80°C. GPU demand is mapped onto the CPU
curve's scale before taking the maximum and averaging. The CPU group follows
only CPU temperature; the GPU keeps control of its own fans.

The explicit role assignment uses channel 2 for the usual ASUS/Nuvoton CPU_FAN
mapping and channels 1, 3 and 4 for case airflow. Individual PWM/RPM control was
checked, but Linux exposes no physical header labels on this board. The reported
wiring puts the NH-D15 on CPU_OPT and the rear case fan on CPU_FAN. Those headers
share control, so that rear fan follows the CPU group's stop/start curve too.
Confirm the cabling when changing fans and update the case channel list if needed.

Each start validates the sensor labels and curve. Invalid or missing sensor data,
invalid fan feedback, failed writes or a fan reporting zero RPM for five seconds
while commanded to spin fail the daemon. Normal exits restore motherboard
automatic control through a Rust recovery guard. Independently, systemd's `ExecStopPost` runs
`host-tools fan-control automatic`, which needs neither the JSON curve nor
Linux temperature providers or D-Bus. It switches each controlled channel to
NCT6798 Smart Fan IV (PWM enable mode 5), using the firmware's existing sensor
selection and hardware curve. The daemon leaves those settings intact. Stopping
the service, including during shutdown, therefore hands control to the motherboard.

The daemon sends systemd a watchdog heartbeat only after a successful control
sample. A stalled loop is killed after ten seconds, then the independent recovery
hook runs. Unrequested exits restart after two seconds, with the start rate limit
disabled so recovery keeps retrying. An explicit systemctl stop leaves the
motherboard in control. This protects against a hung process as well as an exit;
it cannot keep running after an operating-system or hardware failure.

Keep CPU die temperature as the daemon's source: this board's NCT6798 hardware
curve engine cannot select its separate Ryzen TSI input through the driver.
The motherboard fallback uses its firmware-selected sensor instead; its readings
and curve differ from the daemon's CPU/GPU control. The retained firmware curve
on channels 1–4 rises from 60% at 30°C to 100% at 70°C on that sensor.

`hosts/main/fancontrol.service` holds the controller and channel arguments.
It must not depend on `power-profiles-daemon.service`: that daemon is ordered
after `multi-user.target`, while the fan service starts before that target.
Adding the dependency creates a boot ordering cycle. The Rust daemon reads and
subscribes to power profiles over D-Bus, retrying startup if the provider is not ready.

`hosts/main/default.nix` installs the shared unit and loads `k10temp` for CPU
temperature and `nct6775` for fan control on NixOS. On Arch, list both modules
in `HWMON_MODULES` in `/etc/conf.d/lm_sensors` and keep `lm_sensors.service`
enabled. Build `host-tools` with the command above, then install on Arch:

```sh
sudo install -m 0755 pkgs/host-tools/target/release/host-tools /usr/local/libexec/host-tools
sudo install -m 0644 hosts/main/fan-control.json /etc/main-fan-control.json
sudo install -m 0644 hosts/main/fancontrol.service /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl enable --now fancontrol.service
```

After editing the Arch curve, reinstall the JSON and run
`sudo systemctl reload fancontrol.service`. Systemd sends SIGHUP; the daemon
acknowledges completion after validating and applying the new configuration.
Restart the service after replacing its binary or unit. Current profile, raw
temperatures, requested PWM and sampled RPM are available in the root-only
`/run/main-fan-control/status.json`. Home Manager does not own this system service.

## Main's RGB lighting

`hosts/main/main-rgb.service` keeps the Corsair Vengeance RGB Pro DIMMs and
ASUS Aura lighting off. OpenRGB controls only the RAM, using a saved Color
Pulse effect with both colors black and brightness zero. Custom black leaves
these DIMMs white; Direct black does not replace the saved effect. Liquidctl
blanks all Aura RGB/ARGB channels. The private OpenRGB configuration disables
Aura detection to avoid opening the same USB controller twice. Fan speeds are
unchanged.

The oneshot runs at boot and after the suspend, hibernate, hybrid-sleep and
suspend-then-hibernate targets complete. It exits after each run so the next
wake can start it again. No lighting commands run before sleep or during
shutdown, and no RGB daemon runs.
A separate Corsair USB lighting hub has not been detected; lighting on an
undetected controller is not covered.

NixOS installs the unit from `hosts/main/default.nix`. On Arch, keep the
existing `openrgb` and `liquidctl` packages and install the shared unit:

```sh
sudo install -m 0644 hosts/main/main-rgb.service /etc/systemd/system/
sudo install -Dm0644 hosts/main/OpenRGB.json /etc/main-rgb/OpenRGB.json
sudo systemctl daemon-reload
sudo systemctl enable --now main-rgb.service
```

The dedicated configuration retains the disabled keyboard/mouse detectors from
main's working OpenRGB settings. Default detection crashes OpenRGB 1.0 in
hidapi cleanup on main. The configuration is copied into the private
state directory before each start; the interactive OpenRGB settings stay separate.
Arch's existing `rgb-off.service` remains responsible for blanking other
peripherals at boot, before this job. Actual standby darkness still
needs a physical check; motherboard firmware can have separate standby-lighting
settings.
