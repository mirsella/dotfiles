# Standalone Home Manager on Arch (main and laptop). Pacman owns Nix, Git,
# OpenSSH, Atuin and the Rust toolchain; Nix supplies only what Arch lacks.
{ config, lib, pkgs, ... }:
{
  imports = [
    ./btrfs-reclaim.nix
    ./disk-alerts.nix
    ./package-cache.nix
  ];

  targets.genericLinux = {
    enable = true;
    gpu.enable = false;
  };

  # `ssh main bash -lc` skips environment.d and Nushell's env.nu. Without these,
  # Cargo uses ~/.cargo, which has no Kache wrapper, and builds uncached. SDDM
  # sources this file too, so keep it POSIX sh.
  home.file.".profile".text = ''
    export CARGO_HOME="''${CARGO_HOME:-$HOME/.local/share/cargo}"
    export RUSTUP_HOME="''${RUSTUP_HOME:-$HOME/.local/share/rustup}"
    export PATH="$HOME/.local/bin:$PATH"
  '';

  nix.nixPath = [ "nixpkgs=${pkgs.path}" ];

  # Root GC cannot prune Home Manager generations in the user's XDG state.
  nix.gc = {
    automatic = true;
    dates = "daily";
    randomizedDelaySec = "1h";
    options = "--delete-older-than 7d";
  };
  systemd.user.services.nix-gc.Service.ExecStart =
    lib.mkForce "/usr/bin/nix-collect-garbage ${config.nix.gc.options}";

  programs.git.package = null;
  programs.ssh.package = null;
  # Home Manager's daemon feature gates need a version (>= 18.13.0); the shim
  # runs pacman's binary. buildEnv must not follow an external symlink inside
  # its sandbox, so this cannot be a symlink to /usr/bin/atuin.
  programs.atuin.package =
    (pkgs.writeShellScriptBin "atuin" ''
      exec /usr/bin/atuin "$@"
    '').overrideAttrs
      (_: {
        version = "18.23.0";
      });

  systemd.user.services.lspmux.Service.ExecStart =
    lib.mkForce "${config.home.homeDirectory}/.local/share/cargo/bin/lspmux server";
}
