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
    whatsapp = {
      port = 8765;
      description = "WhatsApp MCP (whatsmeow)";
      env = ''
        WHATSAPP_MCP_TOKEN=${placeholder "whatsapp"}
        WHATSAPP_MCP_PUBLIC_ORIGIN=${publicOrigin}
        WHATSAPP_MCP_FULL_HISTORY=1
      '';
      # -allow-remote is what turns on the bearer check; the bind stays loopback.
      exec = [
        (lib.getExe pkgs.whatsapp-mcp) "-store" "/var/lib/whatsapp-mcp"
        "serve" "-allow-remote" "-addr" "127.0.0.1:8765"
      ];
      path = [ pkgs.ffmpeg-headless ];
      health = { tool = "pairing_status"; expect."/state" = "ready"; };
    };
    google-messages = {
      port = 7007;
      description = "Google Messages MCP (OpenMessage)";
      # OpenMessage keeps its bearer in control.token; seed it from SOPS.
      preStart = ''
        install -m 0600 ${config.sops.secrets.messaging-mcp-google-messages.path} \
          /var/lib/openmessage/control.token
      '';
      exec = [ (lib.getExe pkgs.openmessage) "serve" "--mcp-sse" ];
      environment = {
        OPENMESSAGES_DATA_DIR = "/var/lib/openmessage";
        OPENMESSAGES_HOST = "127.0.0.1";
        OPENMESSAGES_PORT = "7007";
      };
      path = [ pkgs.ffmpeg-headless ];
      # Google cookies rotate while connected; a long outage needs a new pairing.
      health = { tool = "get_status"; expect = { "/google/connected" = true; "/google/paired" = true; }; };
    };
    telegram = {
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
        mkdir -p /var/lib/telegram-mcp/files /var/lib/telegram-mcp/state
        echo '{"on":true,"until":null,"by":932980505}' > /var/lib/telegram-mcp/state/bypass.json
      '';
      # No --config: login records accounts in the state directory's .env, and
      # process TELEGRAM_* values from the secrets template override that file.
      exec = [ (lib.getExe pkgs.telegram-mcp) "serve" "--http" "127.0.0.1:8766" ];
      environment = {
        # Keep state out of the working directory: the safeguard refuses any
        # call whose string arguments resolve, relative to it, into state.
        TELEGRAM_STATE_DIR = "/var/lib/telegram-mcp/state";
        TELEGRAM_MCP_LOG_FILE = "off";
        TELEGRAM_FILE_ROOTS = ''["/var/lib/telegram-mcp/files"]'';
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
  stateDir = name: {
    whatsapp = "whatsapp-mcp";
    google-messages = "openmessage";
    telegram = "telegram-mcp";
  }.${name};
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
  # Template names must not depend on placeholders (sops-nix gates them on templates).
  sops.templates = lib.genAttrs [ "whatsapp-mcp.env" "telegram-mcp.env" ] (file: {
    content = services.${lib.removeSuffix "-mcp.env" file}.env;
    owner = user;
  }) // {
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

  systemd.services = lib.mapAttrs' (name: service: lib.nameValuePair (stateDir name) {
    inherit (service) description;
    wantedBy = [ "multi-user.target" ];
    wants = [ "network-online.target" ];
    after = [ "network-online.target" ];
    restartTriggers = lib.optional (config.sops.templates ? "${stateDir name}.env")
      config.sops.templates."${stateDir name}.env".content;
    environment = service.environment or { };
    inherit (service) path;
    preStart = service.preStart or "";
    serviceConfig = {
      User = user;
      Group = user;
      ExecStart = lib.escapeShellArgs service.exec;
      EnvironmentFile = lib.optional (config.sops.templates ? "${stateDir name}.env")
        config.sops.templates."${stateDir name}.env".path;
      StateDirectory = stateDir name;
      StateDirectoryMode = "0700";
      WorkingDirectory = "/var/lib/${stateDir name}";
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
      after = map (name: "${stateDir name}.service") (lib.attrNames services);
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
      ${lib.concatStrings (lib.mapAttrsToList (name: service: let dir = "/var/lib/${stateDir name}"; in ''
        ${name}) shift; exec systemd-run --quiet --pty --wait --collect --service-type=exec \
          -p User=${user} -p Group=${user} -p UMask=0077 -p WorkingDirectory=${dir} \
          ${lib.optionalString (config.sops.templates ? "${stateDir name}.env") "-p EnvironmentFile=${config.sops.templates."${stateDir name}.env".path}"} \
          ${lib.escapeShellArgs (lib.mapAttrsToList (k: v: "--setenv=${k}=${v}") (service.environment or { }))} \
          ${lib.escapeShellArg (lib.head service.exec)} ${lib.optionalString (name == "whatsapp") "-store ${dir}"} "$@" ;;
      '') services)}
        *) echo "usage: messaging-mcp ${lib.concatStringsSep "|" (lib.attrNames services)} ARGS..." >&2; exit 2 ;;
      esac
    '')
  ];
  };
}
