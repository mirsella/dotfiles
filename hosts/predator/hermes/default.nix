{ config, lib, pkgs, inputs, ... }:
let
  cfg = config.predator.hermes;
  owner = "mirsella";
  # Upstream state directories are group-writable. Keep private state and
  # downloads out of the shared "users" group.
  ownerGroup = "hermes-private";
  ownerHome = config.users.users.${owner}.home;
  appMcp = import ../../../modules/agent-mcp-settings.nix { inherit lib; };
  # Use Home Manager's stable link, not the store path: Hermes keys its lazy
  # schema cache on the command, so every launcher rebuild would reconnect all.
  appMcpLauncher = "${ownerHome}/.local/bin/agent-mcp";
  appMcpServers = appMcp.hermesServers appMcpLauncher;
  ownerRuntime = "/run/user/${toString config.users.users.${owner}.uid}";
  ownerEnvironment = {
    HOME = ownerHome;
    XDG_RUNTIME_DIR = ownerRuntime;
    DBUS_SESSION_BUS_ADDRESS = "unix:path=${ownerRuntime}/bus";
  };
  blockedInferenceEnvironment = [ "OPENROUTER_API_KEY" "OPENAI_API_KEY" "OPENCODE_GO_API_KEY" "OPENCODE_ZEN_API_KEY" "OPENCODE_API_KEY" "DEEPINFRA_API_KEY" "MOONSHOT_API_KEY" "ANTHROPIC_API_KEY" "ANTHROPIC_TOKEN" "CLAUDE_CODE_OAUTH_TOKEN" ];
  state = "/var/lib/hermes";
  webappPort = 9120;
  publicHost = "hermes.mirsella.mooo.com";
  publicOrigin = "https://${publicHost}";
  legacyHost = "mirsella.mooo.com";
  legacyOrigin = "https://${legacyHost}";
  legacyOriginPattern = "^${lib.escapeRegex legacyOrigin}$";
  legacyWebappPath = "/hermes-app";
  webappProxy = prefix: ''
    route {
      @foreignWebappOrigin expression `{http.request.header.Origin} != "" && {http.request.header.Origin} != "${if prefix == "" then publicOrigin else legacyOrigin}"`
      respond @foreignWebappOrigin "Same-origin access required" 403
      header {
        Cache-Control no-store
        Referrer-Policy no-referrer
        X-Content-Type-Options nosniff
        X-Frame-Options DENY
      }
      # Hermes handles native sign-in and WebSocket tickets on this listener.
      reverse_proxy 127.0.0.1:${toString webappPort} {
        ${if prefix == "" then ''
          header_up -X-Forwarded-Prefix
        '' else ''
          # Keep existing mobile sessions on the legacy URL running. Hermes
          # accepts one public host; translate only the Origin checked above.
          header_up Host ${publicHost}
          header_up X-Forwarded-Host ${publicHost}
          header_up Origin "${legacyOriginPattern}" "${publicOrigin}"
          header_up X-Forwarded-Prefix ${prefix}
        ''}
      }
    }
  '';
  browserProxy = legacy: ''
    redir /browser /browser/ 308
    handle /browser/* {
      route {
        import private_ui
        ${lib.optionalString legacy ''
          @foreignBrowserOrigin expression `{http.request.header.Origin} != "" && {http.request.header.Origin} != "${legacyOrigin}"`
          respond @foreignBrowserOrigin "Same-origin access required" 403
        ''}
        reverse_proxy 127.0.0.1:9378 {
          header_up X-Hermes-Viewer-Key {$HERMES_VIEWER_KEY}
          header_up -Authorization
          ${lib.optionalString legacy ''
            header_up Origin "${legacyOriginPattern}" "${publicOrigin}"
          ''}
        }
      }
    }
  '';
  browserState = "/var/lib/camofox";
  controlState = "/var/lib/hermes-browser-control";
  browserPath = with pkgs; [ xorg-server x11vnc python3Packages.websockify procps coreutils findutils gnugrep gnused gawk fontconfig bash which util-linux ];
  browserEnvironment = {
    CAMOFOX_BIND_HOST = "127.0.0.1";
    CAMOUFOX_EXECUTABLE = "${pkgs.camoufox}/lib/camoufox/camoufox-bin";
    CAMOFOX_PREWARM = "false";
    SESSION_TIMEOUT_MS = "0";
    BROWSER_IDLE_TIMEOUT_MS = "0";
    TAB_INACTIVITY_MS = "0";
    CAMOFOX_CRASH_REPORT_ENABLED = "false";
    CAMOFOX_DISABLE_DEFAULT_ADDONS = "true";
    CAMOFOX_LOCALE = "en-US";
    CAMOFOX_TIMEZONE = "Europe/Paris";
    CAMOFOX_INTERACTIVE = "novnc";
    ENABLE_VNC = "true";
    VNC_RESOLUTION = "1600x900";
    VNC_BIND = "127.0.0.1";
    VNC_RFB_BIND = "127.0.0.1";
    VNC_PORT = "5900";
    NOVNC_PORT = "6080";
    MAX_SESSIONS = "1";
    MAX_TABS_GLOBAL = "2";
    MAX_TABS_PER_SESSION = "2";
  };
  accountTools = pkgs.runCommand "hermes-account-tools" { nativeBuildInputs = [ pkgs.makeWrapper ]; } ''
    mkdir -p "$out/bin"
    ${lib.concatStringsSep "\n" (lib.mapAttrsToList (name: executable: ''
      makeWrapper ${executable} "$out/bin/${name}" \
        ${lib.concatStringsSep " \\\n        " (lib.mapAttrsToList (variable: value:
          "--set ${variable} ${lib.escapeShellArg value}"
        ) (builtins.removeAttrs ownerEnvironment [ "HOME" ]))}
    '') {
      # pass-cli is the owner's Home Manager wrapper, already on PATH.
      protonmail-cli = lib.getExe pkgs.protonmail-cli;
      gh = lib.getExe pkgs.gh;
      secret-tool = lib.getExe' pkgs.libsecret "secret-tool";
    })}
  '';
  tools = pkgs.buildEnv {
    name = "hermes-workspace-tools";
    paths = with pkgs; [ bashInteractive coreutils findutils gnugrep gnused gawk git ripgrep curl jq python3 nodejs_22 cacert accountTools openssh chezmoi sudo nix sleev ];
  };
  upstreamPackage = inputs.hermes-agent.packages.${pkgs.stdenv.hostPlatform.system}.messaging;
  releaseVersion = (import ../../../modules/hermes-release.nix { inherit inputs lib; }).version;
  camofoxPlugin = pkgs.runCommand "camofox" {
    src = pkgs.fetchFromGitHub {
      owner = "NousResearch";
      repo = "hermes-official-plugins";
      rev = "f814c83d070944b376f16b20379867d64cef3d4b";
      hash = "sha256-dbXHAJ8ooxQgj1XcIiihYwFFH+7xceRrYj5l/RpDzjo=";
    };
  } ''
    cp -r "$src/camofox" "$out"
  '';
  # Nous's provider drives the unmodified Claude Code CLI with the owner's own
  # `claude auth login`; Hermes never sees the subscription credentials.
  claudeSubscriptionPlugin = pkgs.runCommand "claude-subscription-directsdk" {
    src = pkgs.fetchFromGitHub {
      owner = "NousResearch";
      repo = "hermes-official-plugins";
      rev = "4ee5f2e99f354acd93753763439c268fa40af808";
      hash = "sha256-5Z3M3J7+ezgDi/l+SCDN5kHE24X4MlECI+jsx3omR4U=";
    };
  } ''
    cp -r "$src/claude-subscription-directsdk" "$out"
  '';
  claudeProvider = "claude-subscription-directsdk-experimental";
  claudeCommand = lib.getExe pkgs.claude-code;
  nextPromptPlugin = pkgs.runCommand "next-prompt" {
    nativeBuildInputs = [ pkgs.jq ];
    src = pkgs.fetchFromGitHub {
      owner = "soymarketing";
      repo = "hermes-plugin-next-prompt";
      rev = "49b1f8c848f188e5d73c93b03d4771fc0b9ef98b";
      hash = "sha256-q7xzIr1pKfojOr97VOyGYL2c8jTlzjG5b4KkzFOmxak=";
    };
  } ''
    cp -r "$src" "$out"
    chmod u+w "$out" "$out/dashboard"
    # Keep Kyllene's API route independent of Nix's managed directory name.
    jq '.name = "next-prompt"' "$src/dashboard/manifest.json" > "$out/dashboard/manifest.new"
    mv "$out/dashboard/manifest.new" "$out/dashboard/manifest.json"
    # Browser-created sessions can persist as "local" and keep that source
    # when Kyllene resumes them. The plugin still excludes messaging turns.
    substituteInPlace "$out/__init__.py" \
      --replace-fail '_UI_PLATFORMS = frozenset({"", "desktop", "tui"})' \
                     '_UI_PLATFORMS = frozenset({"", "desktop", "tui", "local"})'
  '';
  parakeet = pkgs.callPackage ../../../pkgs/hermes-parakeet/default.nix { ffmpeg = pkgs.ffmpeg-headless; };
  parakeetModel = pkgs.fetchurl {
    url = "https://huggingface.co/handy-computer/parakeet-tdt-0.6b-v3-gguf/resolve/85ac09ea12fc4b1112fa76810059364bc6adc9de/parakeet-tdt-0.6b-v3-Q8_0.gguf";
    hash = "sha256-WFn3eUTvzY6vojpjUHMZYLK1WyID31HzGWZcgH2ALMc=";
  };
  hexSettings = builtins.fromJSON (builtins.readFile ../../../dotfiles/private_dot_config/hex/private_portable-settings.json);
  parakeetVocabulary = pkgs.writeText "hermes-parakeet-vocabulary.json" (builtins.toJSON hexSettings.vocabulary);
  piperVoice = "en_US-lessac-medium";
  piperFrenchVoice = "fr_FR-siwis-medium";
  piperVoiceSource = "https://huggingface.co/rhasspy/piper-voices/resolve/670c4b326e8dfbdbbe6c14a9c5f56d4bb93dcd05";
  piperLanguageModel = pkgs.fetchurl {
    url = "https://dl.fbaipublicfiles.com/fasttext/supervised-models/lid.176.ftz";
    hash = "sha256-jzRyz+hzintgmejpmcPL+uDc0VaWqsfXc4qAOdtgPoM=";
  };
  piperVoices = pkgs.linkFarm "hermes-piper-voices" (lib.concatMapAttrs (dir: voice:
    lib.mapAttrs' (extension: hash:
      let file = "${voice.name}.${extension}"; in
      lib.nameValuePair file (pkgs.fetchurl { url = "${piperVoiceSource}/${dir}/${file}"; inherit hash; })
    ) voice.files
  ) {
    "en/en_US/lessac/medium" = {
      name = piperVoice;
      files.onnx = "sha256-Xv4J5pkCGHgnr2RuGm6dJp3udp+Yd9F7FrG0buqvAZ8=";
      files."onnx.json" = "sha256-7+GcQXvtBV8taZCCSMa6ZQ+hNbyGiw5quz2hgdq2kKA=";
    };
    "fr/fr_FR/siwis/medium" = {
      name = piperFrenchVoice;
      files.onnx = "sha256-sdlG/WjQNHFV+lm84KAYkkq77zwVYRgdtFykY9g5Y+8=";
      files."onnx.json" = "sha256-Oz79vNyukwxA2CVVJxcOxch78F5RC2f1PXX9Ao30D0M=";
    };
  });
  # Apply the runtime patches to upstream's Python wheel.
  package = (import ../../../modules/hermes-patched.nix { inherit inputs lib pkgs; } {
    package = upstreamPackage;
    overrides = {
      version = releaseVersion;
      extraDependencyGroups = [ "piper" ];
    };
    patches = [ ./runtime-compat.patch ./piper-language.patch ../../../modules/hermes-lazy-mcp-cache.patch ];
  }).overrideAttrs (old: {
    # Camofox handles secret-bearing browser operations. Bundle the exact
    # official release pin in the immutable package so Hermes can validate it
    # through its normal bundled-plugin provenance path.
    postInstall = (old.postInstall or "") + ''
      bundled="$out/share/hermes-agent/plugins"
      original=$(readlink -f "$bundled")
      unlink "$bundled"
      mkdir "$bundled"
      # Dashboard plugin APIs must resolve within their own plugin directory.
      (
        shopt -s dotglob
        for plugin in "$original"/*; do
          if [ "''${plugin##*/}" != camofox ]; then
            cp -r "$plugin" "$bundled/"
          fi
        done
      )
      ln -s ${camofoxPlugin} "$bundled/camofox"
    '';
  });
  upstreamCommon = import "${inputs.hermes-agent}/nix/moduleCommon.nix" { inherit lib; };
  gatewayEnvironment = upstreamCommon.mkEnvScript {
    inherit pkgs;
    inherit (config.services.hermes-agent) environment;
  };
  agentUnits = lib.optional cfg.messaging "hermes-agent.service";
  secretUnits = {
    hermes_gateway_env = agentUnits;
    hermes_browser_env = [ "camofox-browser.service" "hermes-browser-control.service" ] ++ agentUnits;
    hermes_control_env = [ "hermes-browser-control.service" ] ++ agentUnits;
    hermes_caddy_env = [ "caddy.service" ];
    hermes_keyring_password = [ "hermes-secret-service.service" ] ++ agentUnits;
  };
  controllerConfig = pkgs.writeText "hermes-browser-control.json" (builtins.toJSON {
    listen = "127.0.0.1:9378";
    backend = "http://127.0.0.1:9377";
    websocket = "ws://127.0.0.1:6080/websockify";
    origin = publicOrigin;
    state = "${controlState}/lifecycle.json";
    novnc = "${pkgs.novnc}/share/webapps/novnc";
  });
  # Native provider policy is checked before alias expansion. Disable both
  # canonical providers and their pinned aliases, including generic endpoints.
  disabledProviders = lib.unique (
    builtins.attrNames (builtins.readDir "${inputs.hermes-agent}/plugins/model-providers") ++ [
      "auto" "moa" "openai" "openai-api" "chatgpt" "chatgpt-codex"
      "opencode" "opencode-go" "opencode_zen" "zen" "glm" "z-ai" "z.ai" "zhipu"
      "x-ai" "x.ai" "grok" "xai-oauth" "grok-oauth" "x-ai-oauth" "xai-grok-oauth"
      "nim" "nvidia-nim" "build-nvidia" "nemotron" "kimi-for-coding" "kimi" "kimi-coding-cn" "moonshot"
      "step" "stepfun-coding-plan" "minimax-cn" "minimax-china" "minimax_cn"
      "claude" "claude-code" "github-copilot" "github" "github-copilot-acp"
      "vercel" "aigateway" "vercel-ai-gateway" "kilo" "kilo-code" "kilo-gateway" "deep-seek"
      "dashscope" "aliyun" "qwen" "alibaba-cloud" "alibaba_coding" "alibaba-coding" "alibaba_coding_plan"
      "hf" "hugging-face" "huggingface-hub" "novita-ai" "novitaai" "mimo" "xiaomi-mimo"
      "tencent" "tokenhub" "tencent-cloud" "tencentmaas" "tencent-tokenplan" "tokenplan" "tencent-lkeap"
      "aws" "aws-bedrock" "amazon-bedrock" "amazon" "arcee-ai" "arceeai" "gmi-cloud" "gmicloud"
      "fireworks-ai" "fw" "solar" "actual-computer" "actualcomputer" "aci"
      "nebius" "nebius-tokenfactory" "nebius-tf" "token-factory" "tokenfactory"
      "lm-studio" "lm_studio" "ollama" "local" "vllm" "llamacpp" "llama.cpp" "llama-cpp"
    ]
  );
  claudeModel = model: { provider = claudeProvider; inherit model; base_url = ""; api_key = ""; };
  reasoningEffort = "high";
  aux = lib.genAttrs [ "vision" "compression" "skills_hub" "approval" "review" "mcp" "title_generation" "memory_query_rewrite" "tts_audio_tags" "voice_chat" "triage_specifier" "kanban_decomposer" "profile_describer" "goal_judge" "curator" "monitor" "background_review" "moa_reference" "moa_aggregator" ] (_: claudeModel "sonnet" // {
    reasoning_effort = reasoningEffort;
  });
  defaults = {
    terminal = { backend = "local"; cwd = "${state}/workspace"; };
    gateway = { allow_all_users = false; unauthorized_dm_behavior = "ignore"; };
    platforms.telegram.extra = {
      group_allow_from = [];
      group_allow_admin_from = [];
      allowed_chats = [ "932980505" ];
      guest_mode = false;
    };
  };
  ownerCli = pkgs.runCommand "hermes-owner-cli" { nativeBuildInputs = [ pkgs.makeWrapper ]; } ''
    mkdir -p "$out/bin"
    makeWrapper ${package}/bin/hermes "$out/bin/hermes" \
      --set HERMES_HOME ${state}/.hermes --set HERMES_MANAGED false \
      --set HERMES_RUNTIME_DIR ${pkgs.emptyDirectory} \
      --set CLAUDE_SUBSCRIPTION_DIRECTSDK_COMMAND ${claudeCommand} \
      --set DISABLE_AUTOUPDATER 1 \
      ${lib.concatMapStringsSep " \\\n      " (name: "--unset ${name}") blockedInferenceEnvironment}
  '';
  hermesMaintenanceIdle = pkgs.writeTextFile {
    name = "hermes-maintenance-idle";
    destination = "/bin/hermes-maintenance-idle";
    executable = true;
    text = ''
      #!${package.hermesVenv}/bin/python3 -I
      from pathlib import Path
      from gateway.control_socket import query_gateway_control

      activity = query_gateway_control(Path("${state}/.hermes"), "active-work", timeout=7)
      if activity is None:
          raise SystemExit("could not verify live Hermes activity")
      count = activity.get("active_agents")
      work = activity.get("active_work")
      if type(count) is not int or count < 0 or not isinstance(work, list):
          raise SystemExit("unexpected Hermes activity response")
      if count or work:
          raise SystemExit("Hermes has active work")
    '';
  };
  hardening = {
    NoNewPrivileges = true;
    ProtectSystem = "strict";
    ProtectHome = true;
    PrivateTmp = true;
    ProtectKernelTunables = true;
    ProtectKernelModules = true;
    ProtectControlGroups = true;
    RestrictSUIDSGID = true;
    LockPersonality = true;
    CapabilityBoundingSet = "";
    UMask = "0077";
    MemoryAccounting = true;
    Restart = "on-failure";
    RestartSec = "5s";
    TimeoutStopSec = "90s";
  };
  ownerService = {
    # Dashboard chat and terminal tools have the same owner access as Telegram.
    NoNewPrivileges = lib.mkForce false;
    ProtectSystem = lib.mkForce false;
    ProtectHome = lib.mkForce false;
    PrivateTmp = lib.mkForce false;
    EnvironmentFile = [ "${ownerHome}/.config/environment.d/55-secrets.conf" ];
    # Keep personal application credentials, but do not expose unrelated
    # inference credentials from the owner's general environment to Hermes.
    UnsetEnvironment = blockedInferenceEnvironment;
    UMask = lib.mkForce "0077";
    Restart = lib.mkForce "on-failure";
    RestartSec = lib.mkForce "5s";
    MemoryAccounting = true;
    BindReadOnlyPaths = [ "/var/lib/camofox-downloads:${state}/workspace/downloads" ];
  };
  # System services skip PAM, so resolve its Cargo and rustup homes here.
  cargoEnvironment = lib.mapAttrs (_: lib.replaceStrings [ "$HOME" ] [ ownerHome ]) {
    inherit (config.environment.sessionVariables) CARGO_HOME RUSTUP_HOME;
  };
  agentEnvironment = ownerEnvironment // cargoEnvironment // {
    HOME = lib.mkForce ownerHome;
    HERMES_MANAGED = lib.mkForce "false";
    PATH = lib.mkForce "/run/wrappers/bin:${cargoEnvironment.CARGO_HOME}/bin:/etc/profiles/per-user/${owner}/bin:/run/current-system/sw/bin:${lib.makeBinPath [ tools package pkgs.systemd ]}";
  };
  renderEnvironment = ''
    test -r ${lib.escapeShellArg config.sops.secrets.hermes_gateway_env.path}
    ${gatewayEnvironment} ${state}/.hermes/.env 0600 ${lib.escapeShellArgs config.services.hermes-agent.environmentFiles}
    ${pkgs.host-tools}/bin/host-tools hermes refresh-context \
      --home ${state}/.hermes \
      --revision ${builtins.hashString "sha256" "${managedState}:${package}"}
  '';
  # Activation updates mutable files without changing either service's command.
  managedState = pkgs.writeText "hermes-managed-state" (
    config.system.activationScripts.hermes-agent-setup.text
    + config.system.activationScripts.hermes-settings.text
  );
  isolationRules = pkgs.writeText "predator-hermes-network.nft" ''
    destroy table inet predator_hermes
    table inet predator_hermes {
      chain output {
        type filter hook output priority -10; policy accept;
        # Loopback is reachable by other local services. Gate raw transports
        # and Caddy's configuration API by the initiating socket's UID too.
        ip daddr 127.0.0.0/8 tcp dport { 9377, 6080 } meta skuid != { "root", "hermes-browser-control" } reject
        ip6 daddr ::1 tcp dport { 9377, 6080 } meta skuid != { "root", "hermes-browser-control" } reject
        ip daddr 127.0.0.0/8 tcp dport { 9378, 2019, ${toString webappPort} } meta skuid != { "root", "${owner}", "caddy" } reject
        ip6 daddr ::1 tcp dport { 9378, 2019, ${toString webappPort} } meta skuid != { "root", "${owner}", "caddy" } reject
        ${lib.optionalString cfg.messaging ''
          # Only the Hermes service account can serve responses to the proxy.
          ip daddr 127.0.0.0/8 tcp sport ${toString webappPort} jump webapp_reply
        ''}
        ip daddr 127.0.0.0/8 tcp dport 5900 meta skuid != { "root", "camofox" } reject
        ip6 daddr ::1 tcp dport 5900 meta skuid != { "root", "camofox" } reject
        # Let private servers answer approved clients; only new outbound
        # connections are subject to the destination restrictions below.
        meta skuid "camofox" ct state established,related accept
        meta skuid "camofox" ip daddr { 127.0.0.53, 192.168.1.1 } udp dport 53 accept
        meta skuid "camofox" ip daddr { 127.0.0.53, 192.168.1.1 } tcp dport 53 accept
        meta skuid "camofox" ip daddr 127.0.0.1 tcp dport 5900 accept
        meta skuid "camofox" ip daddr { 0.0.0.0/8, 10.0.0.0/8, 100.64.0.0/10, 127.0.0.0/8, 169.254.0.0/16, 172.16.0.0/12, 192.168.0.0/16, 198.18.0.0/15, 224.0.0.0/4, 240.0.0.0/4 } reject
        meta skuid "camofox" ip6 daddr { ::/128, ::1/128, fc00::/7, fe80::/10, ff00::/8 } reject
      }
      ${lib.optionalString cfg.messaging ''
        chain webapp_reply {
          meta skuid "${owner}" return
          drop
        }
      ''}
    }
  '';
in {
  options.predator.hermes = {
    enable = lib.mkEnableOption "Hermes with the shared private browser";
    messaging = lib.mkOption { type = lib.types.bool; default = false; description = "Enable the gateway after Telegram secrets and the numeric owner allowlist are provisioned"; };
  };
  config = lib.mkIf cfg.enable {
    # Restart each secret's consumer and its dependent services. Model or
    # Telegram credential changes do not need to close the shared browser.
    sops.secrets = lib.mapAttrs (name: restartUnits: {
      sopsFile = ../../../secrets/hermes.yaml;
      inherit restartUnits;
    } // lib.optionalAttrs (builtins.elem name [ "hermes_gateway_env" "hermes_keyring_password" ]) {
      inherit owner;
      group = ownerGroup;
      mode = "0400";
    }) secretUnits // lib.optionalAttrs cfg.messaging {
      hermes_webapp_env = {
        sopsFile = ../../../secrets/hermes-webapp.env;
        format = "dotenv";
        key = "";
        restartUnits = [ "hermes-agent.service" ];
      };
    };
    users.users.${owner}.uid = 1000;
    home-manager.users.${owner}.home.packages = [ (lib.hiPrio accountTools) ];
    users.groups.camofox = {};
    users.groups.hermes-private.members = [ owner ];
    users.groups.hermes-browser-control = {};
    users.users.camofox = { isSystemUser = true; group = "camofox"; home = browserState; };
    users.users.hermes-browser-control = { isSystemUser = true; group = "hermes-browser-control"; home = controlState; };
    systemd.tmpfiles.rules = [
      "d ${ownerHome}/.config/sleev 0700 ${owner} ${ownerGroup} -"
      "d ${ownerHome}/.local/share/sleev 0700 ${owner} ${ownerGroup} -"
      "d ${ownerHome}/.local/share/keyrings 0700 ${owner} ${ownerGroup} -"
      "d ${browserState} 0750 camofox camofox -"
      "d ${browserState}/profiles 0700 camofox camofox -"
      "d ${browserState}/cache 0700 camofox camofox -"
      "d ${controlState} 0700 hermes-browser-control hermes-browser-control -"
      "d /run/hermes-parakeet 0700 ${owner} ${ownerGroup} -"
      # Only temporary downloaded files are shared, never browser profiles/tmp.
      # The private group shares downloads only with the owner.
      "d /var/lib/camofox-downloads 2750 camofox ${ownerGroup} -"
      "d ${state}/workspace/downloads 0750 ${owner} ${ownerGroup} -"
    ];
    environment.etc."hermes-release-revision".text = "${inputs.hermes-agent.rev}\n";
    environment.etc."hermes-release-tag".text = "v${releaseVersion}\n";
    services.hermes-agent = {
      enable = true;
      inherit package;
      user = owner;
      group = ownerGroup;
      createUser = false;
      stateDir = state;
      workingDirectory = "${state}/workspace";
      addToSystemPackages = false;
      backend.mode = "none";
      environmentFiles = [ config.sops.secrets.hermes_gateway_env.path ];
      documents."AGENTS.md" = builtins.readFile ./agent-AGENTS.md;
      hermesHomeFiles."SOUL.md" = builtins.readFile ./agent-SOUL.md;
      extraPlugins = [ (pkgs.runCommand "hermes-browser-policy" {} ''
        mkdir -p "$out"
        cp ${./browser-policy/plugin.yaml} "$out/plugin.yaml"
        cp ${./browser-policy/__init__.py} "$out/__init__.py"
      '') nextPromptPlugin claudeSubscriptionPlugin ];
      extraPackages = [ tools ];
      environment = {
        HERMES_MANAGED = "false";
        # Nix supplies the runtime dependencies. Do not activate leftover PM
        # downloads from an older install in the owner's mutable Hermes home.
        HERMES_RUNTIME_DIR = "${pkgs.emptyDirectory}";
        # The native delivery policy otherwise rejects our /var/lib workspace.
        # Keep the exception below the state root, away from auth and history.
        HERMES_MEDIA_ALLOW_DIRS = "${state}/workspace";
        CLAUDE_SUBSCRIPTION_DIRECTSDK_COMMAND = claudeCommand;
        # Nix updates Claude Code; stop the plugin from running `claude update`.
        DISABLE_AUTOUPDATER = "1";
        CAMOFOX_URL = "http://127.0.0.1:9378";
        CAMOFOX_USER_ID = "home-browser";
        CAMOFOX_SESSION_KEY = "home-browser";
        CAMOFOX_ADOPT_EXISTING_TAB = "true";
        TELEGRAM_ALLOW_ALL_USERS = "false";
        GATEWAY_ALLOW_ALL_USERS = "false";
      };
      # Keys set here are Nix-owned and reapplied on activation; everything else
      # in the Hermes config stays editable.
      settings = {
        stt = {
          enabled = true;
          provider = "parakeet-v3";
          providers.parakeet-v3 = {
            type = "command";
            # Serialize recordings from the Webapp, Dashboard and messaging
            # gateway so model scratch memory can't pile up on this host.
            command = "${lib.getExe' pkgs.util-linux "flock"} --wait 120 /run/hermes-parakeet/transcribe.lock ${lib.getExe parakeet} ${parakeetModel} ${parakeetVocabulary} {input_path} {output_path}";
            normalize = false;
          };
        };
        voice.voice_chat_mode = "chained";
        tts = {
          provider = "piper";
          piper = {
            voice = piperVoice;
            language_voices = {
              en = piperVoice;
              fr = piperFrenchVoice;
            };
            language_detector = [ (lib.getExe' pkgs.fasttext "fasttext") "predict-prob" piperLanguageModel "-" ];
            voices_dir = toString piperVoices;
            use_cuda = false;
          };
        };
        # Explicit selection enables Firecrawl's public endpoints. Disable the
        # multi-vendor keyless fallback to keep search and extraction on Firecrawl.
        web = { backend = "firecrawl"; keyless_fallback = false; };
        webapp = {
          enabled = cfg.messaging;
          host = "127.0.0.1";
          port = webappPort;
          public_url = publicOrigin;
        };
        browser = { backend = "browserbase"; cloud_provider = "camofox"; };
        approvals.mode = "off";
        security.allow_lazy_installs = false;
        agent.disabled_toolsets = [ "browser-unsupported" ];
        agent.reasoning_effort = reasoningEffort;
        # Kyllene manages the pinned Herald Push install; keep it enabled across switches.
        plugins.enabled = [ "browser-policy" "camofox" "next-prompt" "herald-push" ];
        # Opus on the Claude subscription; auxiliary tasks other than /review
        # use Sonnet and Haiku.
        model = { provider = claudeProvider; default = "opus"; base_url = ""; api_key = ""; };
        # Never spill into paid extra usage once the plan limit is reached.
        plugins.entries.${claudeProvider}.settings.extra_usage = "stop";
        auxiliary = aux // {
          # /review uses Opus like the reviews skill. Hermes ignores this
          # effort and gives the reviewer the session's effort.
          review = claudeModel "opus" // { reasoning_effort = reasoningEffort; };
          openrouter_model = "";
          next_prompt = claudeModel "haiku" // { reasoning_effort = "low"; };
        };
        fallback_providers = [];
        custom_providers = [];
        providers = lib.genAttrs disabledProviders (_: { enabled = false; });
        auth.adopt_external_logins = false;
        skills.external_dirs = [ "${ownerHome}/.agents/skills" ];
        skills.disabled = [ "personal-accounts" ];
        mcp_servers = appMcpServers // config.predator.messagingMcp.hermesServers // {
          # T3 OAuth needs HTTPS when connecting from another host.
          t3-laptop = {
            url = "https://prod-7211ed9b8a5dfa5b.t3coderelay.com/mcp";
            auth = "oauth";
          };
          t3-main = {
            url = "https://prod-33cb189fd4cf6004.t3coderelay.com/mcp";
            auth = "oauth";
          };
        };
      };
    };
    system.activationScripts.hermes-settings = lib.stringAfter [ "hermes-agent-setup" ] ''
      ${pkgs.util-linux}/bin/runuser -u ${owner} -g ${ownerGroup} -- \
        ${pkgs.host-tools}/bin/host-tools hermes-configure \
        --config ${state}/.hermes/config.yaml \
        --defaults ${pkgs.writers.writeJSON "hermes-defaults.json" defaults}
    '';
    systemd.services.sleev-gateway = {
      description = "Sleev inference gateway";
      wantedBy = [ "multi-user.target" ];
      after = [ "network-online.target" ];
      wants = [ "network-online.target" ];
      environment = { HOME = ownerHome; SLEEV_CLI_VERSION = pkgs.sleev.version; };
      serviceConfig = {
        User = owner;
        Group = ownerGroup;
        ExecStart = "${pkgs.sleev}/bin/sleeve-gateway --config ${ownerHome}/.config/sleev/gateway.json --db-path ${ownerHome}/.local/share/sleev/sleeve.sqlite --host 127.0.0.1 --port 17321";
        Restart = "on-failure";
        RestartSec = "5s";
        UMask = "0077";
        MemoryAccounting = true;
      };
    };
    systemd.services.hermes-secret-service = {
      description = "Unlocked personal Secret Service for Proton account tools";
      wantedBy = [ "multi-user.target" ];
      requires = [ "user@${toString config.users.users.${owner}.uid}.service" "sops-install-secrets.service" ];
      after = [ "user@${toString config.users.users.${owner}.uid}.service" "sops-install-secrets.service" ];
      environment = ownerEnvironment;
      serviceConfig = {
        User = owner;
        Group = ownerGroup;
        ExecStart = "${pkgs.gnome-keyring}/bin/gnome-keyring-daemon --foreground --unlock --components=secrets";
        ExecStartPost = "${lib.getExe' pkgs.glib "gdbus"} wait --session --timeout 30 org.freedesktop.secrets";
        StandardInput = "file:${config.sops.secrets.hermes_keyring_password.path}";
        Restart = "on-failure";
        RestartSec = "5s";
        UMask = "0077";
      };
    };
    systemd.services.hermes-agent = {
      restartTriggers = [ managedState ];
      wantedBy = lib.mkForce (lib.optional cfg.messaging "multi-user.target");
      requires = [ "hermes-browser-control.service" "sops-install-secrets.service" "sleev-gateway.service" "hermes-secret-service.service" ];
      after = [ "hermes-browser-control.service" "sops-install-secrets.service" "sleev-gateway.service" "hermes-secret-service.service" ];
      environment = agentEnvironment;
      # Predator installs SOPS through systemd, after native Nix activation.
      # Reuse upstream's env renderer after installation, including on restart.
      preStart = lib.mkBefore renderEnvironment;
      serviceConfig = ownerService // {
        EnvironmentFile = ownerService.EnvironmentFile
          ++ lib.optional cfg.messaging config.sops.secrets.hermes_webapp_env.path;
        # Hermes exits 1 on an unmarked SIGTERM so Restart=on-failure revives
        # it after stray kills. Upstream's own unit marks systemd's stop as
        # planned first, so stops and restarts exit 0 and real failures stay.
        ExecStop = "${package.passthru.hermesVenv}/bin/python -m gateway.systemd_stop_mark";
      };
    };
    systemd.services.hermes-network-isolation = {
      description = "Deny browser access to private networks and raw browser ports";
      wantedBy = [ "multi-user.target" ];
      before = [ "hermes-agent.service" "camofox-browser.service" "hermes-browser-control.service" ];
      after = [ "systemd-sysusers.service" ];
      serviceConfig = { Type = "oneshot"; RemainAfterExit = true; ExecStart = "${pkgs.nftables}/bin/nft -f ${isolationRules}"; };
    };
    systemd.services.camofox-browser = {
      description = "Private lazy Camofox browser and virtual display";
      wantedBy = [ "multi-user.target" ];
      requires = [ "hermes-network-isolation.service" ];
      after = [ "hermes-network-isolation.service" "sops-install-secrets.service" ];
      path = browserPath;
      environment = browserEnvironment // {
        HOME = browserState;
        CAMOFOX_PORT = "9377";
        CAMOFOX_DOWNLOADS_DIR = "/var/lib/camofox-downloads";
        XDG_CACHE_HOME = "${browserState}/cache";
      };
      serviceConfig = hardening // {
        User = "camofox"; Group = "camofox";
        EnvironmentFile = config.sops.secrets.hermes_browser_env.path;
        ExecStart = lib.getExe pkgs.camofox-browser;
        WorkingDirectory = browserState;
        ReadWritePaths = [ browserState "/var/lib/camofox-downloads" ];
        KillMode = "mixed";
      };
    };
    # A passive health request succeeds even if the engine can't start.
    # Check the same binaries on boot and switch, independently of live tabs.
    systemd.services.camofox-launch-check = {
      description = "Verify an isolated Camofox launch, blank tab and VNC display";
      wantedBy = [ "multi-user.target" ];
      after = [ "camofox-browser.service" ];
      path = browserPath;
      environment = browserEnvironment;
      unitConfig.OnFailure = [ "failure-alert@%n.service" ];
      serviceConfig = hardening // {
        Type = "oneshot";
        User = "camofox"; Group = "camofox";
        Restart = "no";
        PrivateNetwork = true;
        PrivatePIDs = true;
        InaccessiblePaths = [ "${browserState}/profiles" "/var/lib/camofox-downloads" controlState ];
        RuntimeDirectory = "camofox-launch-check";
        RuntimeDirectoryMode = "0700";
        TimeoutStartSec = "150s";
        TimeoutStopSec = "15s";
        ExecStart = "${lib.getExe pkgs.host-tools} camofox-launch-check ${controllerConfig} ${lib.getExe pkgs.camofox-browser} ${browserState}/cache";
      };
    };
    systemd.services.hermes-browser-control = {
      description = "Private browser viewer, on-demand startup and idle cleanup";
      wantedBy = [ "multi-user.target" ];
      requires = [ "camofox-browser.service" "hermes-network-isolation.service" ];
      after = [ "camofox-browser.service" "hermes-network-isolation.service" "sops-install-secrets.service" ];
      serviceConfig = hardening // {
        User = "hermes-browser-control"; Group = "hermes-browser-control";
        Type = "notify";
        TimeoutStartSec = 45;
        # Drain the bounded startup/tool request, then checkpoint and stop.
        TimeoutStopSec = 300;
        EnvironmentFile = config.sops.secrets.hermes_control_env.path;
        ExecStart = "${pkgs.host-tools}/bin/host-tools browser-control --config ${controllerConfig}";
        ReadWritePaths = [ controlState ];
      };
    };
    systemd.services.hermes-backup = {
      description = "Back up Hermes runtime state to Tank";
      startAt = "23:20";
      # A persistent timer can fire during boot. Do not cancel pending gateway
      # starts when the backup quiesces services and records their active state.
      after = [ "multi-user.target" ];
      path = [ pkgs.gnutar pkgs.gzip pkgs.util-linux ];
      unitConfig = {
        RequiresMountsFor = [ "/srv/backup" ];
        OnSuccess = [ "healthchecks-ping@hermes-backup.service" ];
      };
      serviceConfig = {
        Type = "oneshot";
        ExecStart = "${pkgs.host-tools}/bin/host-tools hermes backup";
        TimeoutStartSec = "30min";
        UMask = "0077";
      };
    };
    systemd.timers.hermes-backup.timerConfig.Persistent = true;
    # After alone does not pull in the online target during early boot.
    systemd.services.caddy.wants = [ "network-online.target" ];
    systemd.services.caddy.requires = lib.optional cfg.messaging "hermes-network-isolation.service";
    systemd.services.caddy.after = lib.optional cfg.messaging "hermes-network-isolation.service";
    environment.systemPackages = [ pkgs.host-tools pkgs.sops pkgs.ssh-to-age pkgs.sleev pkgs.claude-code ownerCli ]
      ++ lib.optional cfg.messaging hermesMaintenanceIdle;
    services.caddy.virtualHosts.${publicHost}.extraConfig = ''
      @retiredDashboard path /dashboard /dashboard/*
      handle @retiredDashboard {
        respond 404
      }
      ${browserProxy false}
      ${lib.optionalString cfg.messaging ''
        handle {
          ${webappProxy ""}
        }
      ''}
    '';
    services.caddy.virtualHosts.${legacyHost}.extraConfig = lib.mkBefore ''
      @retiredDashboard path /hermes /hermes/*
      handle @retiredDashboard {
        respond 404
      }
      ${browserProxy true}
      ${lib.optionalString cfg.messaging ''
        redir ${legacyWebappPath} ${legacyWebappPath}/ 308
        handle_path ${legacyWebappPath}/* {
          ${webappProxy legacyWebappPath}
        }
      ''}
    '';
  };
}
