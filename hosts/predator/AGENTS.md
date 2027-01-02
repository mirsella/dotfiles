# Predator

## Reboots

- Never reboot or power off Predator unless the owner asks for that directly,
  or you ask and they confirm they are next to it and can restart it by hand.
  It often hangs while rebooting and then stays down until someone presses the
  power button. "Deploy", "finish" or "do all" is not such a request.
- The nightly upgrade doesn't reboot either. A new kernel or initrd waits until
  the owner reboots.
- Newer Lanzaboote and Bootvine versions wait on the laptop's local branch
  `predator-boot-tools`, because only a real reboot can prove them. When the
  owner is next to Predator and agrees to a reboot: rebase it on main, build,
  switch, reboot, then run `sudo predator-boot audit`. Land it and remove this
  point afterwards.

## Deploy

- Stop `nixos-upgrade.timer`, wait for any queued or running
  `nixos-upgrade.service`, and restore the timer if it was active before.
- Follow [Rebuild](../../docs/rebuild.md#rebuild): build the toplevel on main
  or laptop, copy it to Predator, then activate it there as root. Predator's
  nix-daemon is capped at 3 GiB; don't build the system on Predator.
- Adding a package that Predator can't build within that cap: list it in
  `workstationBuilt` in `flake.nix`.
- The daily upgrade uses the deployed Nix-store source, starts building
  in an idle slot from 01:00 to 06:00, activates in one from 04:00 to 08:00,
  and needs 30 GiB free on root. It refreshes every flake input except
  `HELD_INPUTS` in `pkgs/host-tools/src/predator_upgrade.rs`
  and selects only eligible stable patches for Hermes and Immich
  without writing `flake.lock`. It rechecks idleness after building and after
  each backup. A changed Hermes revision or Immich version requires a verified
  backup before activation. Check the running `/etc/hermes-release-tag` and
  `/etc/immich-images.json` before deploying: the checkout can be behind.
- Activation does not run Chezmoi. Apply relevant files and check
  `chezmoi status` for drift. Hermes workspace instructions are re-seeded
  from [`hermes/agent-AGENTS.md`](hermes/agent-AGENTS.md) on activation.

## Boot and storage

- `disko.nix` formats all five data disks. Reinstall by mounting the existing
  storage without disko; preserve LUKS headers, ZFS pools, `/var/lib/sbctl`,
  `/var/lib/predator-boot`, `/etc/ssh/ssh_host_ed25519_key`, and the SOPS
  identity `/var/lib/sops-nix/key.txt`.
- Keep the initrd OS separator and Lanzaboote signature companion hook.
  Signed SHA-256 PCR 11 policies unlock root at `enter-initrd` and data at
  `enter-initrd:leave-initrd`, before host sysinit closes that window. Only
  root unlocks in initrd; data disks use optional runtime crypttab units.
  Run `sudo predator-boot audit` after reboot to verify unlocks and rejection
  after the authorized phase.
- Keep data mounts `legacy` and `nofail`; allow degraded RAIDZ1 imports and
  gate writers on their mounts. A 1 TB HDD can have members in both pools;
  replace both encrypted members. Keep `tank/archive` snapshots local to
  `tank`; do not copy the archive into `backups`. These pools share drives.
- Keep recovery bundles root-only. Preserve atomic publication, retention of
  seven complete recovery/database bundles, and success-only Healthchecks
  pings. Backup schedules and restore steps are in
  [Predator storage](../../docs/predator.md#predator-storage) and
  [authenticated boot](../../docs/boot.md#predator-authenticated-boot).
- Use `gtrash put` for ad-hoc deletion in noninteractive shells. Native
  deletion in scripts is permanent; interactive `rm` already uses gtrash.
