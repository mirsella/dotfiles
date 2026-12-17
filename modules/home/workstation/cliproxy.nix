{ lib, pkgs, ... }:
let
  paceTimer = {
    Timer = {
      OnStartupSec = "1min";
      OnUnitActiveSec = "5min";
      RandomizedDelaySec = "20s";
      AccuracySec = "5s";
    };
    Install.WantedBy = [ "timers.target" ];
  };
in
{
  home.packages = [
    (pkgs.writeShellScriptBin "codex-direct" ''
      unset OPENAI_BASE_URL OPENAI_API_KEY CODEX_API_KEY HTTPS_PROXY https_proxy
      exec "$HOME/.local/bin/codex" -c 'model_provider="openai"' \
        -c 'openai_base_url="https://chatgpt.com/backend-api/codex"' "$@"
    '')
    (pkgs.writeShellScriptBin "claude-direct" ''
      unset ANTHROPIC_BASE_URL ANTHROPIC_API_KEY ANTHROPIC_AUTH_TOKEN HTTPS_PROXY https_proxy
      exec "$HOME/.local/bin/claude" --setting-sources "" "$@"
    '')
  ];

  systemd.user.services.gateway-selector = {
    Unit = {
      Description = "Relay Sleev inference to Predator";
      # sd-switch stops changed services before reloading. A failed switch
      # would strand Sleev without its upstream and cut off active streams.
      X-RestartIfChanged = false;
    };
    Service = {
      ExecStart = "${lib.getExe pkgs.host-tools} cliproxy serve";
      Restart = "always";
      RestartSec = 1;
      UMask = "0077";
    };
    Install.WantedBy = [ "default.target" ];
  };

  systemd.user.services.gateway-failover = {
    Unit = {
      Description = "Switch to native logins after a sustained Predator outage";
      After = [ "sleeve-gateway.service" ];
    };
    Service = {
      ExecStart = "${lib.getExe pkgs.host-tools} cliproxy watch";
      Restart = "on-failure";
      RestartSec = 20;
      UMask = "0077";
    };
    Install.WantedBy = [ "default.target" ];
  };

  systemd.user.services.pace-grant = {
    Unit = {
      Description = "Share promotional balance and recent grant costs with Predator";
      ConditionPathExists = "%h/.cliproxy-rs/gateway.json";
    };
    Service = {
      Type = "oneshot";
      ExecStart = "${lib.getExe pkgs.host-tools} cliproxy grant";
      TimeoutStartSec = 90;
      UMask = "0077";
    };
  };
  systemd.user.services.pace-direct = {
    Unit = {
      Description = "Share direct Sleev request counts with Pace";
      ConditionPathExists = [
        "%h/.cliproxy-rs/pace-api-key"
        "%h/.local/share/sleev/sleeve.sqlite"
      ];
    };
    Service = {
      Type = "oneshot";
      ExecStart = "${lib.getExe pkgs.host-tools} cliproxy direct";
      UMask = "0077";
    };
  };
  systemd.user.timers.pace-direct = paceTimer;
  systemd.user.timers.pace-grant = paceTimer;

  # The clients select CLIProxy per route. Other Sleev providers stay independent.
  xdg.configFile."systemd/user/sleeve-gateway.service.d/20-cliproxy.conf".text = ''
    [Unit]
    Upholds=gateway-selector.service
    After=gateway-selector.service
  '';
}
