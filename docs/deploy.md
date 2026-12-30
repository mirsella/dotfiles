# Deploy

"Deploy" means: commit the work, sync every host's checkout to it, then apply it
only on hosts whose built configuration or applied files changed. Hosts:
`main` and `laptop` (Arch, standalone Home Manager), and `predator` (NixOS).
Run steps for the current host locally; `ssh <host>` reaches the others. On
predator the login shell is nu, so wrap commands with
`ssh predator "bash -c '...'"`. Stop and report on any failed step; do not skip
it and move on.

## 1. Commit and push

1. Review `git status` and the full diff. Commit everything that belongs in
   the repository as one or more conventional commits. Leave out stray
   build output or secrets and say why.
2. Run the [checks](rebuild.md#checks) when Nix files changed.
3. Record `old=$(git rev-parse @{u})`, then `git pull --rebase` and
   `git push`.

### Update packages

When `deploy-plan` lists main or laptop as a target, update everything Nix
manages before pushing:

1. Note whether `deploy-plan` lists Predator. The update changes the shared
   lock file, so Predator always differs afterward; apply it only if it was
   listed before. Otherwise its nightly upgrade picks the update up.
2. With the other work committed, run `nix run .#update-packages -- --workstation`.
   It updates the flake inputs, every package and Blood Hex, and skips Immich.
3. Build both profiles, `.#homeConfigurations.{main,laptop}.activationPackage`.
4. If a package fails to update or build, `git restore` its files, or its input
   in `flake.lock`, and build again. Deploy the rest and report what was held back.
5. Commit the result on its own as `chore(deps): update flake inputs and packages`.

## 2. Sync the other checkouts

On each other host, in `~/dev/dotfiles`:

1. `git status --porcelain` and `git log @{u}..` must both be empty. If the
   host has uncommitted or unpushed work, stop and report it. Never
   overwrite it, stash it, or sync the whole tree over it.
2. Record `old=$(git rev-parse HEAD)`, then `git pull --ff-only`.

## 3. Choose targets

Decide from what actually changes, not from directory guesses alone.
`deploy-plan` (`host-tools deploy-plan`) does this from any host before or
after step 1: it probes every checkout over SSH, evaluates the local working
tree, and prints each host's blockers and the targets below. It only reads.
Run it again after a pull if the local tree differed from what you pushed.
By hand, `git diff --name-only "$old"..HEAD` on each host lists the files that
changed there.

| Target | Apply when |
| --- | --- |
| Predator system | `nix eval --raw .#nixosConfigurations.predator.config.system.build.toplevel.outPath` differs from `readlink -f /run/current-system` (evaluate on predator) |
| Home Manager on main or laptop | `nix eval --raw .#homeConfigurations.<host>.activationPackage.outPath` differs from `readlink -f ~/.local/state/nix/profiles/home-manager` on that host |
| Chezmoi | The range touches `dotfiles/`. Run `chezmoi diff` on each host; apply where it shows changes |
| Arch root maintenance | The range touches `arch/maintenance/` (main and laptop) |
| Laptop UKI | The range touches `arch/laptop-boot.nix` or the boot settings it reads |

Hosts with no target are skipped. Say which ones and why.

## 4. Apply

- **Home Manager (main, laptop):**
  `out=$(nix build .#homeConfigurations.$(hostname).activationPackage --no-link --print-out-paths) && "$out/activate"`
  Home Manager leaves the running Predator relay in place across switches.
  Sleev's `Upholds` starts it again if it stops. Check `host-tools cliproxy status`
  after activation. New relay code takes effect on the next start; if it must
  run immediately, drain active inference before restarting the relay on one
  workstation at a time.
- **Sleev gateway (main, laptop):** `sleev upgrade` can stop the local gateway
  for several minutes. Run it from a shell independent of that gateway.
  Check `t3-idle-watchdog --once` and `ss -tn state established '( sport = :17321 )'`
  on the target first. If T3 is busy or connections remain, defer the upgrade.
  The updater stops the gateway for database migration (4 min 10 s on main
  for 1.8.19). Check `~/.local/state/sleev/debug-logs/cli/lifecycle.log`
  for migration and upgrade completion. Starting the service during migration
  can put the old gateway back on the database while the updater is using it.
  Afterward, verify `curl -fsS http://127.0.0.1:17321/__sleev_local/health`
  reports the intended version. If the upgrade has exited and the unit is
  inactive, run `systemctl --user start sleeve-gateway` and check again.
  `host-tools cliproxy status` checks the relay and Predator separately.
- **Local model server (main, laptop):** the switch leaves a running
  `llama-server` on its old binary and models so it cannot drop a model in
  the middle of a request. After a Home Manager switch, run
  `systemctl --user restart llama-server`. If
  `curl -s 127.0.0.1:8080/models | jq -r '.data[] | select(.status.value == "loaded" or .status.value == "loading") | .id'`
  prints a model, a local session may be using it; ask before restarting.
- **Chezmoi:** `chezmoi apply`. Its hooks sync T3, Hex and Blood Hex settings
  and merge edits made on both sides. Report any setting they name as changed on
  both, and any error that stops them. They skip tools missing from `PATH`, as
  in `ssh laptop "bash -c '...'"`, so start with
  `export PATH="$HOME/.nix-profile/bin:$HOME/.local/bin:$PATH"` and check that `blood-hex-settings` and `t3-settings` report. When `chezmoi.toml`
  itself changed, apply again to run its new hooks.
- **Arch root maintenance:** from the checkout root,
  `sudo "$(command -v host-tools)" arch-maintenance`.
- **Laptop UKI:** boot-sensitive. Ask before running
  `sudo /usr/local/libexec/host-tools arch-uki ~/.local/share/arch-uki`. See
  [Laptop authenticated boot](boot.md#laptop-authenticated-boot-arch).
- **Main fan or RGB units:** read [Main rules](../hosts/main/AGENTS.md) first.
- **Predator system:** follow [Predator rules](../hosts/predator/AGENTS.md):
  1. Record whether `nixos-upgrade.timer` is active, stop it, and wait for
     any running `nixos-upgrade.service` to finish.
  2. Build on main or laptop, from the pushed checkout, and copy the closure:
     `toplevel=$(nix build .#nixosConfigurations.predator.config.system.build.toplevel --print-out-paths --no-link)`,
     then `nix copy --no-check-sigs --to 'ssh://predator?remote-program=sudo nix-store' "$toplevel"`.
  3. If `$toplevel/etc/hermes-release-revision` differs from Predator's
     `/etc/hermes-release-revision`, run
     `sudo systemctl start hermes-backup.service` and confirm it succeeded.
  4. On Predator, `sudo predator-boot switch "$toplevel"`. A `RebootRequired` outcome
     means the new system needs a reboot. The nightly upgrade reboots for a new
     kernel or initrd once Predator is idle. Report it, and don't reboot
     unless asked.
  5. Restart the timer if it was active before.

## 5. Verify

On each host that was applied, `systemctl --failed` and
`systemctl --user --failed` show no new failures, and the out path from step 3
is now the active one. Report per host: applied, skipped (with the reason), or
failed (with the error).
