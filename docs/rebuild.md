# Rebuild and checks

## Rebuild

Main and laptop build their standalone Home Manager generation and activate it
as the user; there is no `home-manager` CLI:

```sh
"$(nix build ".#homeConfigurations.$(hostname).activationPackage" --no-link --print-out-paths)/activate"
```

Pacman/AUR own their application binaries, except Hex and the writable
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

Packages listed in `workstationBuilt` in `flake.nix` (CLIProxy and Telegram
MCP, whose generated TL crate needs more than 3.4 GB in rustc) come from the separate
`nixpkgs-workstation-built` input. The daily upgrade keeps that input and
Telegram's `rust-overlay` toolchain locked,
so it reuses their copied store paths instead of rebuilding them.

Predator's daily upgrade refreshes every direct flake input except those in
`HELD_INPUTS` in `pkgs/host-tools/src/predator_upgrade.rs`, so nixpkgs, Home
Manager and the CachyOS kernel move to their latest revisions. It
builds against the deployed configuration's read-only source in the Nix
store. Inputs pinned to a revision or tag in `flake.nix` stay put, and so do
package sources under `pkgs/`; `nix-update` advances those on a workstation.
The upgrade keeps `sleev-offline`, `hex` and `neovim-nightly-overlay` locked.
Sleev, Slack MCP and the paired Camofox server and Camoufox engine need
manual upgrades.

On boot and each system switch, `camofox-launch-check.service` starts a
second copy of the installed browser with a private network and a disposable
profile. It copies the engine cache with symlinks intact so a stale link can
fail the check. It opens a blank tab, waits for VNC, saves the test profile
and stops. A failure emails the reason. The live browser stays on demand.

The nightly upgrade overrides the Hermes inputs and `immich-pins` for one
build, leaving Git and `flake.lock` alone. A Hermes revision change requires a verified
backup from `hermes-backup.service`.

Hermes and Immich accept consecutive stable patches within the installed
minor release. The upgrade reads `/etc/hermes-release-tag` and
`/etc/immich-images.json` and checks each release on GitHub. Missing patches,
empty notes, compatibility warnings or a failed lookup keep that app at its
installed version. The job logs the reason and continues the system update.
If the build with a Hermes patch fails, Predator retries once with the installed
revision. If that build also fails, it reports a system upgrade failure.
Immich also stays put if Compose changes or an image lookup or pull fails.
PostgreSQL and Valkey stay pinned. Before switching versions it requires healthy
containers, a fresh `db-backup.service` bundle and a full read of `immich.dump`
with `pg_restore`. It checks all four digests, health and the API version after
the switch. These checks cannot rule out an undocumented breaking change.

Predator emails once per release that needs review. If the check, download or patch build
fails twice in a row for the same installed version, it sends one email and
waits for a successful check before alerting again. It records accepted mail
in `/var/lib/predator-upgrade` and retries failed delivery on the next run
if the issue persists. These notices leave the NixOS update running.

Preview with `host-tools update-immich --nightly-preview /etc/immich-images.json`
on Predator. `predator-boot switch` refuses older Hermes and Immich versions
and a different revision of the same Hermes tag. If the checkout is behind,
update `hermes-agent` in `flake.nix` and `flake.lock` to match Predator's
`/etc/hermes-release-tag` and `/etc/hermes-release-revision`. For Immich, copy
the running pins into `modules/nixos/immich/images.json` and review them.
`host-tools update-immich` in the checkout also proposes newer minor releases
within the current major. Review their release notes before deploying.

The timer starts checking at 01:00 local time. It waits until there are no
open logins, SSH connections, recent web traffic, CLIProxy requests in the last 10
minutes, active Hermes work, heavy load, or running backups or storage
maintenance. A session in `closing` has already logged out. Web sockets need
empty queues and at least ten seconds without sending or receiving data.
CLIProxy use comes from its `pace-events-*.jsonl` request log,
not from sockets: Caddy keeps idle upstream connections to `:8317`. The build
must start in an idle slot before 06:00. It usually takes under 30 minutes, but
large rebuilds have taken over two hours, so a late one can miss activation,
which waits for an idle slot from 04:00 to 08:00. Each check also needs 30 GiB
free on root. Without an idle slot, before or after the build, the run skips
the day. Too little free space fails it.
`/nix/var/nix/gcroots/predator-upgrade` keeps a build that wasn't activated,
so the next run can reuse it. The idle check runs before the build, after the
build, and again after each pre-switch backup. A failed run emails the cause
through `failure-alert@`. Skipped nights email only every third one since the
last upgrade, with what kept Predator busy; the count is in
`/var/lib/predator-upgrade/skipped.json`.
The upgrade runs `nix store gc` after a successful switch. If the build
leaves less than 30 GiB free, it also collects before the activation check
while the result link protects the new system. Only the existing midnight
job prunes generations under the signed boot policy.
A successful switch restarts affected services. NixOS keeps CLIProxy running
until the restart step when its unit or executable changes.
`nix run .#update-packages` on a workstation tracks stable releases; the nightly
input refresh does not advance this source pin. Check for active streams before
manual switches too. Caddy can wait for a new listener, but cannot resume a
partially delivered response. If the booted kernel or initrd is not the
activated system's, the upgrade then reboots in an idle slot before 08:00. A
night that stays busy leaves the reboot to a later one. Clear a manual
`bootctl set-default` pin to an older kernel first, or every successful night
reboots again.
The upgrade pings its own Healthchecks.io check after a successful switch and
after a skipped night, so that check covers nights when it failed or never ran.
Until the dedicated ping URL is installed from the `nixos-upgrade`
key in `secrets/predator-upgrade-healthchecks.yaml` (SOPS-encrypted), the job
does not run. Set the check to a one-day period with two days and six hours
of grace, so it emails once after three nights without a ping.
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
