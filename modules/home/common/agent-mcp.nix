{ config, lib, options, pkgs, ... }:
let
  mcp = import ../../agent-mcp-settings.nix { inherit lib; };
  inherit (mcp) inventory;
  # One pinned browser-mcp release for Claude, Codex and OpenCode. Codex trusts
  # its hooks by content hash, so a release bump must update both hashes.
  browser = inventory.browser;
  browserRoot = pkgs.runCommand "browser-mcp-${browser.version}" {
    src = pkgs.fetchurl {
      url = "https://registry.npmjs.org/${browser.package}/-/browser-mcp-${browser.version}.tgz";
      hash = browser.npmIntegrity;
    };
    nativeBuildInputs = [ pkgs.host-tools ];
  } ''
    mkdir "$out"
    tar -xzf "$src" --strip-components=1 -C "$out"
    actual=$(host-tools codex-plugin-hash "$out")
    if [ "$actual" != ${lib.escapeShellArg browser.codexContentHash} ]; then
      echo "browser-mcp ${browser.version}: Codex content hash is $actual; update codexContentHash in agent-tools/mcp.json" >&2
      exit 1
    fi
  '';
  workstation = config.programs.agent-tools.enable;
  # The same Computer Use MCP release OpenCode installs from npm. Claude Code
  # has no plugin for it, so it gets the server and its skill from this tarball.
  computerUse = inventory.computerUse;
  computerUseRoot = pkgs.runCommand "computer-use-mcp-${computerUse.version}" {
    src = pkgs.fetchurl {
      url = "https://registry.npmjs.org/${computerUse.package}/-/computer-use-mcp-${computerUse.version}.tgz";
      hash = computerUse.npmIntegrity;
    };
  } ''
    mkdir "$out"
    tar -xzf "$src" --strip-components=1 -C "$out"
  '';
  # Adapt Claude's hook envelope to the published browser hook protocol. Keep
  # Claude IDs distinct from Codex IDs and use the broker's queued cleanup.
  browserHook = "${lib.getExe pkgs.host-tools} claude-browser-hook "
    + lib.escapeShellArg "${browserRoot}/vendor/browser-mcp";
  launcherPath = ".local/bin/agent-mcp";
  launcherCommand = "${config.home.homeDirectory}/${launcherPath}";
  credentialDir = "${config.xdg.configHome}/agent-mcp/credentials";
  slackUploadDir = "${config.xdg.dataHome}/agent-mcp/slack-uploads";
  directServers = mcp.directServers launcherCommand;
  launchTarget = name: server:
    let
      # Google Workspace OAuth clients; google-messages is a plain bearer server.
      google = lib.elem server.credential [ "google-personal" "google-work" ];
      stateName =
        if google && lib.hasSuffix "-voxride" name
        then "${lib.removeSuffix "-voxride" name}-work"
        else name;
      withCredential = variable: args: [
        (lib.getExe pkgs.host-tools)
        "mcp-with-credential"
        "${credentialDir}/${server.credential}"
        variable
      ] ++ args;
      bridge = [ (lib.getExe pkgs.mcp-remote) server.url "--transport" "http-only" ];
      command =
        if name == "fly" then withCredential "FLY_API_TOKEN" [
          (lib.getExe pkgs.flyctl) "mcp" "server"
        ]
        else if name == "slack" then withCredential "SLACK_MCP_XOXP_TOKEN" [
          (lib.getExe pkgs.slack-mcp-server) "--transport" "stdio"
        ]
        else if lib.hasPrefix "notion-" name then withCredential "NOTION_TOKEN" [
          (lib.getExe pkgs.notion-mcp-server)
        ]
        else if google then bridge ++ [
          # Older clients that declare elicitation still get Workspace's
          # approval flow, which only exists in MCP 2026-07-28, instead of
          # results with data omitted.
          "--protocol" "auto"
          "--authorization-server" "https://accounts.google.com"
          "--disable-resource-parameter"
          "--static-oauth-client-info" "@${credentialDir}/${server.credential}"
        ]
        else withCredential "AGENT_MCP_TOKEN" (bridge ++ [
          "--header" "Authorization: Bearer \${AGENT_MCP_TOKEN}"
        ]);
    in ''
      ${lib.escapeShellArg name})
        export MCP_REMOTE_CONFIG_DIR=${lib.escapeShellArg "${config.xdg.stateHome}/agent-mcp/${stateName}"}
        ${lib.optionalString google ''
          export MCP_REMOTE_REFRESH_SEED=${lib.escapeShellArg "${credentialDir}/${server.credential}"}
          seed_revision=$(${lib.getExe' pkgs.coreutils "sha256sum"} < "$MCP_REMOTE_REFRESH_SEED")
          # A replaced seed must not reuse tokens cached under a previous grant.
          MCP_REMOTE_CONFIG_DIR="$MCP_REMOTE_CONFIG_DIR/''${seed_revision%% *}"
          # Workspace policy asks before agents read external data. Clients
          # often cannot show that question, so remember approval per tool.
          export MCP_REMOTE_APPROVAL_CHOICE=ALLOW_TOOL_ALWAYS
        ''}
        ${lib.optionalString (name == "slack") ''
          ${lib.getExe' pkgs.coreutils "mkdir"} -p ${lib.escapeShellArgs [ "${config.xdg.cacheHome}/agent-mcp/slack" slackUploadDir ]}
           export SLACK_MCP_USERS_CACHE=${lib.escapeShellArg "${config.xdg.cacheHome}/agent-mcp/slack/users.json"}
           export SLACK_MCP_CHANNELS_CACHE=${lib.escapeShellArg "${config.xdg.cacheHome}/agent-mcp/slack/channels.json"}
           export SLACK_MCP_ADD_MESSAGE_TOOL=true
           export SLACK_MCP_UPDATE_MESSAGE_TOOL=true
           export SLACK_MCP_DELETE_MESSAGE_TOOL=true
           export SLACK_MCP_REACTION_TOOL=true
           export SLACK_MCP_ATTACHMENT_TOOL=true
           export SLACK_MCP_FILE_UPLOAD_TOOL=true
          export SLACK_MCP_FILE_UPLOAD_PATHS=${lib.escapeShellArg slackUploadDir}
        ''}
        exec ${lib.escapeShellArgs command}
        ;;
    '';
  launcher = pkgs.writeShellScript "agent-mcp" ''
    set -eu
    umask 077
    if [ "$#" -ne 1 ]; then
      printf 'Usage: agent-mcp TARGET\n' >&2
      exit 2
    fi
    case "$1" in
      ${lib.concatStrings (lib.mapAttrsToList launchTarget inventory.direct)}
      *) printf 'agent-mcp: unknown target: %s\n' "$1" >&2; exit 2 ;;
    esac
  '';
  claudeServers = (lib.mapAttrs (_: server:
    builtins.removeAttrs server [ "enabled" "toolTimeoutSec" "oauth" ]
  ) (lib.filterAttrs (_: server: server.enabled) inventory.servers))
    // (lib.mapAttrs (_: server: server // { type = "stdio"; })
      (lib.filterAttrs (name: _: inventory.direct.${name}.enabled or true) directServers));
  migratedServerNames = pkgs.writeText "claude-managed-mcp-names.json"
    (builtins.toJSON ([ "browser" "computer_use" "composio" "google-calendar" "notion" ]
      ++ builtins.attrNames inventory.servers ++ builtins.attrNames directServers));
in
{
  # Home Manager's personal plugin supplies generated MCP configuration without
  # tracking ~/.claude.json, which also contains login and runtime state.
  programs.claude-code = {
    enable = true;
    # Workstations keep the writable native install and its self-updater;
    # Predator's Hermes module supplies its own Nix Claude Code.
    package = null;
    mutableSettings = true;
    # The browser needs the desktop's executable and graphical session, as in
    # OpenCode's workstation-only plugin list.
    mcpServers = claudeServers // lib.optionalAttrs workstation {
      browser = { type = "stdio"; command = "${browserRoot}/vendor/browser-mcp"; };
      # The launcher recovers the graphical session environment when missing.
      # npm publishes it without the executable bit, so bash runs it, as in the
      # package's own .mcp.json.
      computer_use = {
        type = "stdio";
        command = lib.getExe pkgs.bash;
        args = [ "${computerUseRoot}/host/mcp-server" "mcp" "--compact-tools" ];
      };
    };
    settings.syncClaudeAiSkills = false;
    settings.env = { MCP_TIMEOUT = "40000"; MCP_TOOL_TIMEOUT = "540000"; };
    settings.hooks = lib.optionalAttrs workstation {
      PreToolUse = [{
        matcher = "^mcp__(browser|plugin_hm_browser)__.*$";
        hooks = [{ type = "command"; command = "${browserHook}"; timeout = 5; }];
      }];
      SessionEnd = [{
        hooks = [{ type = "command"; command = "${browserHook}"; timeout = 3; }];
      }];
    };
  };
  # Every host's MCP inventory starts the Context7 broker from this path.
  home.packages = [ pkgs.context7-account-broker ];
  home.file = {
    "${launcherPath}".source = launcher;
    ".local/bin/context7-account-broker" = {
      source = lib.getExe pkgs.context7-account-broker;
      force = true;
    };
  } // lib.optionalAttrs workstation {
    # Codex installs its plugin from this stable path.
    ".local/share/browser-mcp/current".source = browserRoot;
    ".claude/skills/browser-automation".source = "${browserRoot}/skills/browser-automation";
    ".claude/skills/computer-use-mcp".source = "${computerUseRoot}/skills/computer-use-mcp";
  };
  services = lib.optionalAttrs (options.services ? hermes-agent) {
    hermes-agent.settings.mcp_servers = mcp.hermesServers launcherCommand;
  };
  # Old user-scoped entries override plugin configuration. Retire only these
  # managed names; retain authentication, project state, and unrelated MCPs.
  home.activation.claudeManagedMcp = lib.hm.dag.entryAfter [ "linkGeneration" ] (
    lib.hm.generators.mkImpureConfigMerger {
      inherit pkgs;
      path = "${config.home.homeDirectory}/.claude.json";
      staticSettings = migratedServerNames;
      format = "json";
      empty = "{}";
      mode = "600";
      jqOperation = builtins.readFile ./claude-managed-mcp.jq;
    }
  );
}
