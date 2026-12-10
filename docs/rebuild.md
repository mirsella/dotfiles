# Rebuild and checks

## Rebuild

Main and laptop build their standalone Home Manager generation and activate it
as the user; there is no `home-manager` CLI:

```sh
"$(nix build ".#homeConfigurations.$(hostname).activationPackage" --no-link --print-out-paths)/activate"
```

Pacman/AUR own their application binaries, except Hex, the CLI behind the
`~/.local/bin/codexbar` launcher (pinned in `pkgs/codexbar-cli`) and the writable
agent installs in [docs/agents.md](agents.md). Chezmoi owns editable application
dotfiles; Home Manager activation does not run it. Root-owned Arch files come
from `arch/`; see [Custom service programs](#custom-service-programs).

Predator is the only NixOS host. Its nix-daemon is capped at 3 GiB, so build
its system on main or laptop, copy the closure as root on Predator (the copy is
unsigned; `sudo nix-store --serve` makes it trusted), and activate it there:

```sh
toplevel=$(nix build .#nixosConfigurations.predator.config.system.build.toplevel --print-out-paths --no-link)
nix copy --no-check-sigs --to 'ssh://predator?remote-program=sudo nix-store' "$toplevel"
ssh predator "sudo predator-boot switch $toplevel"
```

Packages listed in `workstationBuilt` in `flake.nix` (Telegram MCP, whose
generated TL crate needs more than 3.4 GB in rustc) come from the separate
`nixpkgs-workstation-built` input. The daily upgrade refreshes only `nixpkgs`,
so it reuses their copied store paths instead of rebuilding them.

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

The workstation Home Manager profiles mask `akonadi_control.service`, including
starts requested through D-Bus. KMail, KOrganizer and other KDE PIM apps are
unused, so their Akonadi database stays off even if a package installs it again.
Remove the mask from `modules/home/workstation/default.nix` before using those apps.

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
unlock-generator test with:

```sh
nix build .#checks.x86_64-linux.data-unlock --no-link
```

These tests use generated units and disposable files; they do not activate a system.

## Custom service programs

`pkgs/host-tools` contains the Rust implementations of our recurring host jobs.
Nix and systemd define their schedules, dependencies, users and permissions.
The subcommands cover storage alerts and mail, database and recovery backups,
Beszel and Nextcloud setup, lid display control, Ryzen power limits, Btrfs headroom checks and manual Wake-on-LAN.

Home Manager installs `host-tools` on every host. On the Arch workstations,
run the root installer from the checkout root:

```sh
sudo "$(command -v host-tools)" arch-maintenance
```

It pins the running Nix build in the `/nix/var/nix/profiles/host-tools` profile,
so garbage collection keeps it, and links `/usr/local/libexec/host-tools` to it
for the system units. Run it again after a host-tools change that a root unit uses.

Tests for the recurring programs live in `pkgs/host-tools/src/tests.rs` and run
as part of the Nix package build. Python remains only in manual/one-time tools
and their tests; upstream application internals are managed by their packages.
