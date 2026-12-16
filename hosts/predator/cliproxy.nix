{ lib, pkgs, ... }:
let
  home = "/var/lib/cliproxy";
  state = "${home}/.cliproxy-rs";
  # Resolve helpers against the active system, even across a nightly switch.
  tools = "/run/current-system/sw/bin/host-tools";
  probe = "/run/current-system/sw/bin/curl --noproxy '*' -fsS --max-time 4 --retry 3 --retry-delay 2 --retry-connrefused --retry-all-errors -o /dev/null http://127.0.0.1:8317/healthz";
  sandbox = {
    User = "cliproxy";
    Group = "cliproxy";
    StateDirectory = "cliproxy";
    StateDirectoryMode = "0700";
    WorkingDirectory = home;
    UMask = "0077";
    PrivateTmp = true;
    PrivateDevices = true;
    NoNewPrivileges = true;
    ProtectSystem = "strict";
    ProtectHome = true;
    CapabilityBoundingSet = "";
    LimitCORE = 0;
  };
in
{
  users.groups.cliproxy = { };
  users.users.cliproxy = {
    isSystemUser = true;
    group = "cliproxy";
    inherit home;
  };

  systemd.services.cliproxy = {
    description = "Private Claude and Codex subscription gateway";
    wantedBy = [ "multi-user.target" ];
    after = [ "network.target" ];
    startLimitIntervalSec = 0;
    # Even environment-only NixOS changes can restart a service. Pick up
    # gateway upgrades with an explicit restart after draining streams.
    restartIfChanged = false;
    serviceConfig = sandbox // {
      ExecStartPre = "${tools} cliproxy-init --server";
      ExecStart = "${lib.getExe pkgs.cliproxy} --config ${state}/config.yaml";
      ExecStartPost = probe;
      Restart = "always";
      RestartSec = 5;
    };
  };

  # A provider outage or an empty subscription is not a gateway failure.
  systemd.services.cliproxy-health = {
    description = "Check CLIProxy's loopback listener";
    after = [ "cliproxy.service" ];
    onFailure = [ "cliproxy-recover.service" "failure-alert@%n.service" ];
    serviceConfig = sandbox // {
      Type = "oneshot";
      ExecStart = probe;
    };
  };
  systemd.services.cliproxy-recover = {
    description = "Restart an unresponsive CLIProxy";
    serviceConfig = {
      Type = "oneshot";
      ExecStart = "/run/current-system/sw/bin/systemctl --no-block restart cliproxy.service";
    };
  };
  systemd.timers.cliproxy-health = {
    wantedBy = [ "timers.target" ];
    timerConfig = {
      OnBootSec = "2min";
      OnUnitActiveSec = "1min";
      AccuracySec = "5s";
    };
  };

  systemd.services.cliproxy-pace = {
    description = "Update shared subscription readings and Claude priority";
    after = [ "cliproxy.service" ];
    requisite = [ "cliproxy.service" ];
    unitConfig.ConditionPathExists = "${state}/auth/claude-native.json";
    serviceConfig = sandbox // {
      Type = "oneshot";
      ExecStart = [
        "${tools} pace --cached"
        "${tools} cliproxy-route-claude --sync false"
      ];
      StandardOutput = "null";
    };
  };
  systemd.timers.cliproxy-pace = {
    wantedBy = [ "timers.target" ];
    timerConfig = {
      OnCalendar = "*:*";
      AccuracySec = "5s";
    };
  };
}
