{
  config,
  lib,
  pkgs,
  ...
}:
{
  # The widget comes from Nix so the local patches apply until upstream ships them.
  home.packages = [ pkgs.codexbar-plasmoid ];

  # Plasma can search /usr/share before the Nix profile, selecting an unpatched
  # distro copy. Its user data directory always takes precedence.
  xdg.dataFile."plasma/plasmoids/com.github.psimaker.codexbar".source =
    "${pkgs.codexbar-plasmoid}/share/plasma/plasmoids/com.github.psimaker.codexbar";

  # The widget calls this path, so it gets the pinned Nix CLI even when pacman
  # installs a newer /usr/bin/codexbar.
  home.file.".local/bin/codexbar" = {
    source = lib.getExe pkgs.codexbar-cli;
    force = true;
  };

  # CodexBar atomically replaces its writable config. Keep the SOPS snapshot
  # separate so CLI settings and refreshed cookies cannot replace a secret link.
  sops.secrets.codexbar_config = {
    sopsFile = ../../../secrets/codexbar.yaml;
    key = "config_json";
    path = "${config.xdg.configHome}/codexbar/shared-config.json";
    mode = "0600";
  };
}
