{ lib, pkgs, ... }:
let
  home = "/var/lib/cliproxy";
  state = "${home}/.cliproxy-rs";
  # Resolve helpers against the active system, even across a nightly switch.
  tools = "/run/current-system/sw/bin/host-tools";
  # Score the applet's actual forecast, including paired routing and 5h caps.
  forecast = pkgs.writeText "pace-forecast.js" (
    builtins.readFile ../../modules/home/workstation/plasma/plasmoids/pace/Pace.js
    + ''
      const report = JSON.parse(std.in.readAsString())
      const result = report.accounts.map(() => null)
      for (const row of summary(report, report.checked).rows) {
          if (row.missing || row.downtime == null) continue
          for (const p of row.plans)
              if (p.left > 0) result[report.accounts.indexOf(p.source)] = { empty: p.empty }
      }
      print(JSON.stringify(result))
    ''
  );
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
      ExecStartPre = "${tools} cliproxy server init";
      Environment = "PACE_ACTIVITY_DIR=${state}";
      ExecStart = "${lib.getExe pkgs.cliproxy} --config ${state}/config.yaml";
      ExecStartPost = probe;
      # CLIProxy cuts off streaming responses when it stops. Wait up to ten
      # minutes for Caddy to have none in flight; keep this above that. Only
      # root may read Caddy's admin API, so the drain runs outside the sandbox.
      ExecStop = "+${tools} cliproxy server drain";
      TimeoutStopSec = "11min";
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

  # Renewal failures need a human, not a restart of a healthy gateway.
  systemd.services.cliproxy-logins = {
    description = "Check Claude and Codex renewal deadlines";
    onFailure = [ "failure-alert@%n.service" ];
    serviceConfig = sandbox // {
      Type = "oneshot";
      PrivateNetwork = true;
      ExecStart = "${tools} cliproxy server check-logins";
    };
  };
  systemd.timers.cliproxy-logins = {
    wantedBy = [ "timers.target" ];
    timerConfig = {
      OnBootSec = "5min";
      OnUnitActiveSec = "1h";
    };
  };

  # Export only ten-minute assistant counts. The gateway must not be able to
  # read the Hermes database, credentials, or the user's home directory.
  systemd.services.cliproxy-hermes-counts = {
    description = "Summarize Hermes activity for Pace";
    unitConfig.ConditionPathExists = "${state}/auth/claude-native.json";
    environment.HOME = "/home/mirsella";
    serviceConfig = {
      Type = "oneshot";
      User = "mirsella";
      Group = "cliproxy";
      SupplementaryGroups = [ "hermes-private" ];
      RuntimeDirectory = "pace-hermes";
      RuntimeDirectoryMode = "0750";
      RuntimeDirectoryPreserve = "yes";
      ExecStart = "${tools} cliproxy server hermes";
      ProtectSystem = "strict";
      ProtectHome = "read-only";
      PrivateNetwork = true;
      NoNewPrivileges = true;
    };
  };
  systemd.services.cliproxy-pace = {
    description = "Update shared subscription readings and Claude priority";
    after = [ "cliproxy.service" "cliproxy-hermes-counts.service" ];
    requisite = [ "cliproxy.service" ];
    environment = {
      PACE_QJS = "${pkgs.quickjs}/bin/qjs";
      PACE_FORECAST = "${forecast}";
    };
    unitConfig.ConditionPathExists = "${state}/auth/claude-native.json";
    serviceConfig = sandbox // {
      Type = "oneshot";
      ExecStart = "${tools} cliproxy server collect";
    };
  };
  systemd.timers.cliproxy-hermes-counts = {
    wantedBy = [ "timers.target" ];
    timerConfig = {
      OnBootSec = "1min";
      OnCalendar = "*:0/5";
      AccuracySec = "5s";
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
      ExecStart = "${lib.getExe pkgs.host-tools} cliproxy server api";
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
      encode gzip
      header Cache-Control "no-store"
      reverse_proxy unix//run/cliproxy-pace/pace.sock
    }
  '';
}
