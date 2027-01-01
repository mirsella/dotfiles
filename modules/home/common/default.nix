# Every host's home: main and laptop through standalone Home Manager on Arch,
# Predator through its NixOS configuration.
{ lib, pkgs, ... }:
{
  imports = [
    ./agent-tools.nix
    ./atuin.nix
    ./git.nix
    ./lspmux.nix
    ./ssh.nix
  ];

  home = {
    username = "mirsella";
    homeDirectory = "/home/mirsella";
    stateVersion = "26.05";
    packages = [ pkgs.system-upgrade ];
    activation.rustupNightly = lib.hm.dag.entryAfter [ "writeBoundary" ] ''
      export CARGO_HOME="$HOME/.local/share/cargo" RUSTUP_HOME="$HOME/.local/share/rustup"
      if ! rustup toolchain list 2>/dev/null | grep -q '^nightly'; then
        run rustup toolchain install nightly --profile minimal --component rust-src
      fi
      run rustup default nightly
    '';
  };

  # Apply unit changes on every switch, Arch included. Modes without a user
  # manager (a bare SSH login) skip the reload instead of failing.
  systemd.user.startServices = true;

  nix.keepOldNixPath = false;
}
