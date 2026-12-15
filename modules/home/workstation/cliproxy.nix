{ lib, pkgs, ... }:
let
  syncService = provider: client: timeout: {
    Unit = {
      Description = "Sync the linked ${client} session into CLIProxy";
      ConditionPathExists = "%h/.cliproxy-rs/auth/${provider}-native.json";
    };
    Service = {
      Type = "oneshot";
      ExecStart = "${lib.getExe pkgs.host-tools} cliproxy-sync-${provider}";
      TimeoutStartSec = timeout;
      UMask = "0077";
    };
  };
  syncTimer = schedule: {
    Timer = { OnStartupSec = "10s"; } // schedule;
    Install.WantedBy = [ "timers.target" ];
  };
in
{
  home.packages = [ pkgs.cliproxy ];

  systemd.user.services.cliproxy-claude = syncService "claude" "Claude Code" 45;
  systemd.user.timers.cliproxy-claude = syncTimer { OnCalendar = "*:0/2"; AccuracySec = "10s"; };
  systemd.user.services.cliproxy-codex = syncService "codex" "Codex ChatGPT" 60;
  systemd.user.timers.cliproxy-codex = syncTimer { OnCalendar = "*:0/5"; };

  systemd.user.services.cliproxy-route-claude = {
    Unit = {
      Description = "Apply the Claude routing policy selected in Pace";
      After = [ "cliproxy.service" "cliproxy-claude.service" ];
      Requisite = [ "cliproxy.service" ];
      ConditionPathExists = "%h/.cliproxy-rs/auth/claude-native.json";
    };
    Service = {
      Type = "oneshot";
      ExecStart = "${lib.getExe pkgs.host-tools} cliproxy-route-claude";
      UMask = "0077";
    };
  };
  systemd.user.timers.cliproxy-route-claude = syncTimer { OnCalendar = "*:*"; AccuracySec = "5s"; };

  systemd.user.services.cliproxy-cache = {
    Unit = {
      Description = "Summarize local Claude cache usage for Pace";
      After = [ "cliproxy.service" ];
      Requisite = [ "cliproxy.service" ];
      ConditionPathExists = "!%h/.cliproxy-rs/cache-disabled";
    };
    Service = {
      Type = "oneshot";
      ExecStart = "${lib.getExe pkgs.host-tools} cliproxy-cache";
      UMask = "0077";
    };
  };
  systemd.user.timers.cliproxy-cache = syncTimer { OnUnitActiveSec = "40s"; AccuracySec = "2s"; };

  systemd.user.services.cliproxy = {
    Unit = {
      Description = "CLIProxy local subscription gateway";
      Before = [ "sleeve-gateway.service" "t3code.service" ];
    };
    Service = {
      ExecStartPre = "${lib.getExe pkgs.host-tools} cliproxy-init";
      ExecStart = "${lib.getExe pkgs.cliproxy} --config %h/.cliproxy-rs/config.yaml";
      WorkingDirectory = "%h";
      UMask = "0077";
      Restart = "always";
      RestartSec = 3;
    };
    Install.WantedBy = [ "default.target" ];
  };

  # The clients select CLIProxy per route. Other Sleev providers stay independent.
  xdg.configFile."systemd/user/sleeve-gateway.service.d/20-cliproxy.conf".text = ''
    [Unit]
    Wants=cliproxy.service
    After=cliproxy.service
  '';
}
