{ config, lib, pkgs, ... }:
{
  xdg.configFile."opencode/credit-routing/claude.path".text =
    "${pkgs.opencode-extensions}/share/opencode/credit-routing-claude";
  home.packages = [ pkgs.claude-credit-router pkgs.libnotify ];
  systemd.user.services.claude-credit-router = {
    Unit = {
      Description = "Claude promotional API credits before native subscription usage";
      ConditionPathExists = "${config.xdg.configHome}/claude-credit-router/config.json";
    };
    Service = {
      ExecStart = "${lib.getExe pkgs.claude-credit-router} serve";
      EnvironmentFile = "${config.xdg.configHome}/${(import ../user-secrets.nix).env_secrets}";
      Restart = "on-failure";
      RestartSec = 30;
      UMask = "0077";
      NoNewPrivileges = true;
      PrivateTmp = true;
      ProtectSystem = "strict";
      ProtectHome = "read-only";
      # A distinct parent avoids systemd's legacy ~/.config migration heuristic.
      StateDirectory = "credit-router";
      ReadWritePaths = [ "${config.xdg.stateHome}/credit-router" ];
      RestrictAddressFamilies = [ "AF_UNIX" "AF_INET" "AF_INET6" ];
    };
    Install.WantedBy = [ "default.target" ];
  };
}
