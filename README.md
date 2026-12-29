# Machine configuration

The flake discovers host directories under `hosts/` and uses each directory name
as the hostname. A host with `hardware-configuration.nix` runs NixOS and exports
`nixosConfigurations.<hostname>`; the others run Arch and export a standalone
Home Manager `homeConfigurations.<hostname>`.

| Host | System | Machine-specific settings |
| --- | --- | --- |
| `main` | Arch, Plasma | Rust CPU/GPU fan controller, RGB off, power button |
| `laptop` | Arch, Plasma | RyzenAdj limits, fingerprint reader, signed UKI |
| `predator` | NixOS, always-on server | Secure Boot, encrypted storage, ZFS and server services |

- `modules/home/common/` is the home every host gets: Git, SSH, Atuin, lspmux,
  agent tools and the shared MCP inventory.
- `modules/home/arch/` adapts that home to pacman-owned Nix and tools on the Arch
  hosts, plus their disk alerts, package cache and Btrfs upkeep.
- `modules/home/workstation/` holds main and laptop's desktop programs, including
  Blood Hex and the Hermes CLI. Both `hosts/{main,laptop}/home.nix` import it and keep only
  hardware and per-device values.
- `modules/nixos/` and `hosts/predator/` hold Predator's system;
  `hosts/predator/home.nix` adds its Nix-provided CLI tools.
- `arch/` holds the root-owned Arch files that Home Manager cannot manage.
- `dotfiles/` is the chezmoi source for editable application config.
- `pkgs/host-tools` implements the recurring host jobs in Rust.

| Topic | Guide |
| --- | --- |
| Installing main or laptop, package list | [docs/install.md](docs/install.md) |
| Rebuilding hosts, checks and host-tools | [docs/rebuild.md](docs/rebuild.md) |
| Deploying a commit to every affected host | [docs/deploy.md](docs/deploy.md) |
| Workstation widgets, CodexBar, Hex, memory, ADB, RyzenAdj | [docs/workstation.md](docs/workstation.md) |
| OpenCode, Codex, Claude Code, T3 Code, MCPs and prompts | [docs/agents.md](docs/agents.md) |
| Bootvine and authenticated boot | [docs/boot.md](docs/boot.md) |
| Predator storage, photos and power | [docs/predator.md](docs/predator.md) |
| Main's fans and RGB | [docs/main-hardware.md](docs/main-hardware.md) |
| Nextcloud, LAN hosts, SSH keys, desktop config | [docs/local-operations.md](docs/local-operations.md) |
| Workspace and cache cleanup | [docs/sweep.md](docs/sweep.md) |
