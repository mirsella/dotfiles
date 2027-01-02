# Dotfiles

- Work in `~/dev/dotfiles`. The flake discovers `hosts/<hostname>/`: a host
  with `hardware-configuration.nix` (only `predator`) is NixOS; the others
  (`main`, `laptop`) are Arch with standalone Home Manager from `home.nix`.
- Home modules live in `modules/home/{common,arch,workstation}/`, one file per
  program. Put anything main and laptop could share in `workstation/`; host
  `home.nix` files keep only hardware and per-device values. Root-owned Arch
  files live in `arch/`, Predator's system in `modules/nixos/` and
  `hosts/predator/`. Chezmoi owns editable app config under `dotfiles/`;
  `.chezmoiignore` marks Home Manager paths.
- Review staged and unstaged changes before `chezmoi add`, `edit`, or `re-add`:
  Chezmoi can commit and push unrelated work. Retire one-time migrations after
  all affected hosts finish; keep deployment evidence in Git history.
- Write host automation in Rust. Reuse `pkgs/host-tools` for shared operations
  and give app runtimes their own packages. Build deployed jobs in Nix with
  pinned dependencies; runtime needs no compiler, dependency downloads, or
  writable build cache. Nightly `cargo -Zscript` is for one-offs.

## Read before working on

| Area | Guidance |
| --- | --- |
| "Deploy" | [Deploy](docs/deploy.md): commit and push everything, fast-forward the other checkouts, then apply only on hosts whose built configuration or applied files changed. The request authorizes those steps. |
| Host rebuilds and recovery | [Rebuild](docs/rebuild.md#rebuild). Before any Predator deploy, boot, storage, or backup work, read [Predator rules](hosts/predator/AGENTS.md). `disko.nix` formats all five data disks; use it only for a fresh Predator install. |
| "Check my latest system upgrade" | [System upgrades](docs/system-upgrade.md): where `system_upgrade` keeps its logs, and how to fix the errors and warnings in them. |
| Main fan control | [Main rules](hosts/main/AGENTS.md) apply to the unit, curves, and Rust controller. |
| Host tools, tests, and workspace cleanup | [Host tools rules](pkgs/host-tools/AGENTS.md) and [sweep operations](docs/sweep.md). `sweep` alone owns workspace cleanup. |
| Desktop, app config, and skills | [Local operations](docs/local-operations.md#desktop-and-agent-configuration), [OpenCode extensions](docs/agents.md#opencode-extensions), and [MCPs](docs/agents.md#direct-app-mcps). |
| Nextcloud, LAN hosts, SSH keys, and manual system files | [Local operations](docs/local-operations.md). Use the configured `nextcloud:` rclone remote. |

Keep this file for rules that apply across the repo and links to rules that
apply to specific work. Put commands and recovery procedures in the relevant
guide; read the linked rules before editing across directories.

## Verify

- Use Git-backed flake refs (`.`, `.#package`, or an absolute path without
  `path:`) so `.agents-local/` stays out of the source. Add new local source
  files to the Git index before evaluating.
- For a full evaluation, materialize Hermes's filtered sources first:
  `nix eval .#ci.drvPath --raw --no-update-lock-file`, then
  `nix flake check . --no-build --no-update-lock-file`. See
  [Checks](docs/rebuild.md#checks) for executable checks. GitHub Actions builds `.#ci`.
