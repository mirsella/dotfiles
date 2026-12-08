{
  config,
  isNixOS,
  lib,
  pkgs,
  ...
}:
{
  # Arch may also have pacman's codexbar-cli on PATH; the widget ignores it and
  # calls ~/.local/bin/codexbar. The widget comes from Nix on every host so the
  # local patches apply until upstream ships them.
  home.packages = [ pkgs.codexbar-plasmoid ] ++ lib.optionals isNixOS [ pkgs.codexbar-cli ];

  # Plasma can search /usr/share before the Nix profile, selecting an unpatched
  # distro copy. Its user data directory always takes precedence.
  xdg.dataFile."plasma/plasmoids/com.github.psimaker.codexbar".source =
    "${pkgs.codexbar-plasmoid}/share/plasma/plasmoids/com.github.psimaker.codexbar";

  # The widget calls this path, so every host gets the pinned Nix CLI even when
  # pacman installs a newer /usr/bin/codexbar on Arch.
  home.file.".local/bin/codexbar" = {
    source = lib.getExe pkgs.codexbar-cli;
    force = true;
  };

  # CodexBar atomically replaces its writable config. Keep the SOPS snapshot
  # separate so CLI settings and refreshed cookies cannot replace a secret link.
  sops.secrets.codexbar_config = {
    sopsFile = ../../secrets/codexbar.yaml;
    key = "config_json";
    path = "${config.xdg.configHome}/codexbar/shared-config.json";
    mode = "0600";
  };
}
