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
      '';
      # -allow-remote is what turns on the bearer check; the bind stays loopback.
      exec = [
        (lib.getExe pkgs.whatsapp-mcp) "-store" "/var/lib/whatsapp-mcp"
        "serve" "-allow-remote" "-addr" "127.0.0.1:8765"
      ];
      path = [ pkgs.ffmpeg-headless ];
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
      preStart = "mkdir -p /var/lib/telegram-mcp/files";
      exec = [
        (lib.getExe pkgs.telegram-mcp) "--config" config.sops.templates."telegram-mcp.env".path
        "serve" "--http" "127.0.0.1:8766"
      ];
      environment = {
        TELEGRAM_STATE_DIR = "/var/lib/telegram-mcp";
        TELEGRAM_MCP_LOG_FILE = "off";
        TELEGRAM_FILE_ROOTS = ''["/var/lib/telegram-mcp/files"]'';
      };
      path = [ pkgs.ffmpeg-headless ];
    };
  };
  stateDir = name: {
    whatsapp = "whatsapp-mcp";
    google-messages = "openmessage";
    telegram = "telegram-mcp";
  }.${name};
in
{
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
  });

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
  }) services;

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

  # Run login and pairing commands as the service user with the same state.
  environment.systemPackages = [
    (pkgs.writeShellScriptBin "messaging-mcp" ''
      set -eu
      case "''${1:-}" in
        whatsapp) shift; exec sudo -u ${user} ${lib.getExe pkgs.whatsapp-mcp} -store /var/lib/whatsapp-mcp "$@" ;;
        google-messages) shift; exec sudo -u ${user} env OPENMESSAGES_DATA_DIR=/var/lib/openmessage ${lib.getExe pkgs.openmessage} "$@" ;;
        telegram) shift; exec sudo -u ${user} env TELEGRAM_STATE_DIR=/var/lib/telegram-mcp TELEGRAM_MCP_LOG_FILE=off \
          ${lib.getExe pkgs.telegram-mcp} --config ${config.sops.templates."telegram-mcp.env".path} "$@" ;;
        *) echo "usage: messaging-mcp whatsapp|google-messages|telegram ARGS..." >&2; exit 2 ;;
      esac
    '')
  ];
}
