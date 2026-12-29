{ config, lib, pkgs, ... }:
# Messaging MCP daemons. Each listens on loopback with its own bearer token;
# Caddy publishes /mcp/<name> on the public host. Clients use the same token
# through the agent-mcp launcher (credential = the server name).
let
  user = "messaging-mcp";
  publicOrigin = "https://mirsella.mooo.com";
  secretsFile = ../../secrets/agent-mcp.json;
  secret = key: {
    inherit key;
    sopsFile = secretsFile;
    format = "json";
    owner = user;
  };
  placeholder = key: config.sops.placeholder."messaging-mcp-${key}";
  services = {
    whatsapp = rec {
      unit = "whatsapp-mcp";
      port = 8765;
      description = "WhatsApp MCP (whatsmeow)";
      env = ''
        WHATSAPP_MCP_TOKEN=${placeholder "whatsapp"}
        WHATSAPP_MCP_PUBLIC_ORIGIN=${publicOrigin}
        WHATSAPP_MCP_FULL_HISTORY=1
      '';
      command = [ (lib.getExe pkgs.whatsapp-mcp) "-store" "/var/lib/${unit}" ];
      # -allow-remote is what turns on the bearer check; the bind stays loopback.
      args = [ "serve" "-allow-remote" "-addr" "127.0.0.1:${toString port}" ];
      path = [ pkgs.ffmpeg-headless ];
      health = { tool = "pairing_status"; expect."/state" = "ready"; };
    };
    google-messages = rec {
      unit = "openmessage";
      port = 7007;
      description = "Google Messages MCP (OpenMessage)";
      # OpenMessage keeps its bearer in control.token; seed it from SOPS.
      preStart = ''
        install -m 0600 ${config.sops.secrets.messaging-mcp-google-messages.path} \
          /var/lib/${unit}/control.token
      '';
      command = [ (lib.getExe pkgs.openmessage) ];
      args = [ "serve" "--mcp-sse" ];
      environment = {
        OPENMESSAGES_DATA_DIR = "/var/lib/${unit}";
        OPENMESSAGES_HOST = "127.0.0.1";
        OPENMESSAGES_PORT = toString port;
      };
      path = [ pkgs.ffmpeg-headless ];
      # Google cookies rotate while connected; a long outage needs a new pairing.
      health = { tool = "get_status"; expect = { "/google/connected" = true; "/google/paired" = true; }; };
    };
    telegram = rec {
      unit = "telegram-mcp";
      port = 8766;
      description = "Telegram MCP (grammers)";
      env = ''
        TELEGRAM_API_ID=${placeholder "telegram-api-id"}
        TELEGRAM_API_HASH=${placeholder "telegram-api-hash"}
        TELEGRAM_HTTP_TOKEN=${placeholder "telegram"}
      '';
      # The server refuses to start when a file root is missing.
      # The indefinite bypass the approval bot's /bypass would set, for the
      # logged-in account (932980505): calls never wait for owner approval.
      # Hard refusals (safeguard files, folders outside the file roots) remain.
      preStart = ''
        mkdir -p /var/lib/${unit}/files /var/lib/${unit}/state
        echo '{"on":true,"until":null,"by":932980505}' > /var/lib/${unit}/state/bypass.json
      '';
      # No --config: login records accounts in the state directory's .env, and
      # process TELEGRAM_* values from the secrets template override that file.
      command = [ (lib.getExe pkgs.telegram-mcp) ];
      args = [ "serve" "--http" "127.0.0.1:${toString port}" ];
      environment = {
        # Keep state out of the working directory: the safeguard refuses any
        # call whose string arguments resolve, relative to it, into state.
        TELEGRAM_STATE_DIR = "/var/lib/${unit}/state";
        NUMERA_TELEGRAM_MCP_LOG_FILE = "off";
        TELEGRAM_FILE_ROOTS = builtins.toJSON [ "/var/lib/${unit}/files" ];
      };
      path = [ pkgs.ffmpeg-headless ];
      health = { tool = "get_me"; expect."/_" = "users.userFull"; };
    };
  };
  healthConfig = pkgs.writers.writeJSON "messaging-mcp-health.json" (lib.mapAttrsToList (name: service: {
    inherit name;
    inherit (service.health) tool expect;
    url = "http://127.0.0.1:${toString service.port}/mcp";
    token_file = config.sops.secrets."messaging-mcp-${name}".path;
  }) services);
  hermesTokenVar = name: "MESSAGING_MCP_${lib.toUpper (lib.replaceStrings [ "-" ] [ "_" ] name)}_TOKEN";
in
{
  # Hermes runs on this host: it reaches the daemons on loopback instead of
  # through Caddy, with the bearers from its own environment file.
  options.predator.messagingMcp.hermesServers = lib.mkOption {
    readOnly = true;
    default = lib.mapAttrs (name: service: {
      url = "http://127.0.0.1:${toString service.port}/mcp";
      headers.Authorization = "Bearer \${${hermesTokenVar name}}";
      enabled = true;
      lazy = true;
    } // (import ../../modules/agent-mcp-settings.nix { inherit lib; }).hermesToolFilter name) services;
  };

  config = {
  users.users.${user} = {
    isSystemUser = true;
    group = user;
  };
  users.groups.${user} = { };

  sops.secrets = lib.listToAttrs (map (key: lib.nameValuePair "messaging-mcp-${key}" (secret key))
    [ "whatsapp" "google-messages" "telegram" "telegram-api-id" "telegram-api-hash" ]);
  sops.templates = lib.mapAttrs' (_: service: lib.nameValuePair "${service.unit}.env" {
    content = service.env;
    owner = user;
  }) (lib.filterAttrs (_: service: service ? env) services) // {
    # Rendered into ~/.hermes/.env by the Hermes units' preStart (run as the owner).
    "hermes-messaging-mcp.env" = {
      content = lib.concatStrings (lib.mapAttrsToList (name: _: ''
        ${hermesTokenVar name}=${placeholder name}
      '') services);
      owner = config.services.hermes-agent.user;
      restartUnits = [ "hermes-agent.service" ];
    };
  };
  services.hermes-agent.environmentFiles = [ config.sops.templates."hermes-messaging-mcp.env".path ];

  systemd.services = lib.mapAttrs' (_: service: lib.nameValuePair service.unit {
    inherit (service) description path;
    wantedBy = [ "multi-user.target" ];
    wants = [ "network-online.target" ];
    after = [ "network-online.target" ];
    restartTriggers = lib.optional (service ? env) service.env;
    environment = service.environment or { };
    preStart = service.preStart or "";
    serviceConfig = {
      User = user;
      Group = user;
      ExecStart = lib.escapeShellArgs (service.command ++ service.args);
      EnvironmentFile = lib.optional (service ? env) config.sops.templates."${service.unit}.env".path;
      StateDirectory = service.unit;
      StateDirectoryMode = "0700";
      WorkingDirectory = "/var/lib/${service.unit}";
      Restart = "always";
      RestartSec = "10s";
      UMask = "0077";
      NoNewPrivileges = true;
      PrivateTmp = true;
      PrivateDevices = true;
      ProtectSystem = "strict";
      ProtectHome = true;
      ProtectKernelTunables = true;
      ProtectKernelModules = true;
      ProtectControlGroups = true;
      RestrictNamespaces = true;
      RestrictSUIDSGID = true;
      LockPersonality = true;
      RestrictAddressFamilies = [ "AF_INET" "AF_INET6" "AF_UNIX" ];
      SystemCallArchitectures = "native";
    };
  }) services // {
    messaging-mcp-health = {
      description = "Check the messaging MCP sessions";
      after = lib.mapAttrsToList (_: service: "${service.unit}.service") services;
      unitConfig.OnSuccess = [ "healthchecks-ping@messaging-health.service" ];
      serviceConfig = {
        Type = "oneshot";
        User = user;
        Group = user;
        ExecStart = "${pkgs.host-tools}/bin/host-tools mcp-health ${healthConfig}";
      };
    };
  };
  systemd.timers.messaging-mcp-health = {
    wantedBy = [ "timers.target" ];
    timerConfig = { OnBootSec = "10min"; OnUnitActiveSec = "15min"; };
  };

  # Rewrite Host to the loopback bind: the daemons reject other authorities.
  services.caddy.virtualHosts."mirsella.mooo.com".extraConfig = lib.mkBefore (lib.concatStrings
    (lib.mapAttrsToList (name: service: ''
      handle /mcp/${name} {
        rewrite * /mcp
        reverse_proxy 127.0.0.1:${toString service.port} {
          header_up Host 127.0.0.1:${toString service.port}
        }
      }
    '') services));

  # Run login and pairing commands (as root) in the service's user, working
  # directory and environment: `messaging-mcp <name> ARGS...`.
  environment.systemPackages = [
    (pkgs.writeShellScriptBin "messaging-mcp" ''
      set -eu
      case "''${1:-}" in
      ${lib.concatStrings (lib.mapAttrsToList (name: service: ''
        ${name}) shift; exec systemd-run --quiet --pty --wait --collect --service-type=exec \
          -p User=${user} -p Group=${user} -p UMask=0077 -p WorkingDirectory=/var/lib/${service.unit} \
          ${lib.optionalString (service ? env) "-p EnvironmentFile=${config.sops.templates."${service.unit}.env".path}"} \
          ${lib.escapeShellArgs (lib.mapAttrsToList (k: v: "--setenv=${k}=${v}") (service.environment or { }))} \
          ${lib.escapeShellArgs service.command} "$@" ;;
      '') services)}
        *) echo "usage: messaging-mcp ${lib.concatStringsSep "|" (lib.attrNames services)} ARGS..." >&2; exit 2 ;;
      esac
    '')
  ];
  };
}
