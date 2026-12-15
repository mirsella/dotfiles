{
  config,
  lib,
  pkgs,
  ...
}:
{
  # Pace still reads the separate Claude Platform promotional grant.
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
