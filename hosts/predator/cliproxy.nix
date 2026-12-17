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
    # The startup model catalog download needs a route and DNS; network.target has neither.
    wants = [ "network-online.target" ];
    after = [ "network-online.target" ];
    startLimitIntervalSec = 0;
    # Keep serving during the activation itself, then restart on unit changes.
    stopIfChanged = false;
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

  # Caddy can connect to this socket, but cannot read the gateway state.
  systemd.services.cliproxy-pace-api = {
    description = "Authenticated Pace report and routing API";
    wantedBy = [ "multi-user.target" ];
    wants = [ "cliproxy.service" ];
    after = [ "cliproxy.service" ];
    serviceConfig = sandbox // {
      RuntimeDirectory = "cliproxy-pace";
      RuntimeDirectoryMode = "0711";
      ExecStart = "${lib.getExe pkgs.host-tools} pace-api";
      Restart = "on-failure";
      RestartSec = 5;
    };
  };
  services.caddy.virtualHosts."mirsella.mooo.com".extraConfig = lib.mkBefore ''
    handle_path /inference/* {
      @generation {
        method POST
        path /v1/messages /v1/messages/count_tokens /v1/responses /v1/responses/compact
      }
      @models {
        method GET
        path /v1/models
      }
      route {
        reverse_proxy @generation 127.0.0.1:8317 {
          # Retry dial failures only, never a POST already sent upstream.
          lb_try_duration 12s
          lb_try_interval 250ms
        }
        reverse_proxy @models 127.0.0.1:8317
        respond 404
      }
    }
    handle /pace/v1/* {
      header Cache-Control "no-store"
      reverse_proxy unix//run/cliproxy-pace/pace.sock
    }
  '';
}
