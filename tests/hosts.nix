# Host-role boundaries and hazards that a plain evaluation would not catch.
flake:
let
  inherit (flake.inputs.nixpkgs) lib;
  server = flake.nixosConfigurations.predator.config;
  serverHome = server.home-manager.users.mirsella;
  homes = lib.mapAttrs (_: home: home.config) flake.homeConfigurations;
  workstationHomes = builtins.attrValues homes;
  hasHomeTool = name: home: lib.any (pkg: lib.getName pkg == name) home.home.packages;
  fanUnit = builtins.readFile ../hosts/main/fancontrol.service;
  fanDirectives = lib.concatStrings (
    lib.filter (line: !(lib.hasPrefix "#" line)) (lib.splitString "\n" fanUnit)
  );
in
assert lib.assertMsg (
  builtins.attrNames flake.nixosConfigurations == [ "predator" ]
  && builtins.attrNames flake.homeConfigurations == [ "laptop" "main" ]
) "Host discovery must build Predator as NixOS and main and laptop as standalone Arch homes";
assert lib.assertMsg (lib.all (
  home:
  home.systemd.user.services.kache.Service.ExecStart
  == [ "${home.home.file.".local/bin/kache".source} daemon run" ]
) workstationHomes) "Cargo's managed kache wrapper must match the daemon binary";
assert lib.assertMsg (lib.all (home:
  lib.all (widget:
    let
      # Plasma keeps the command until the next login, so it must run a Home
      # Manager link that activations repoint, not a store path GC can drop.
      command = widget.config.General.command or null;
      executable = lib.head (lib.splitString " " command);
    in
    command == null
    || home.home.file ? ${lib.removePrefix "${home.home.homeDirectory}/" executable}
  ) home.programs.plasma.desktop.widgets
) workstationHomes) "Plasma widgets must run stable Home Manager links, not store paths";
assert lib.assertMsg (
  !lib.hasInfix "power-profiles-daemon" fanDirectives
) "The fan unit must not depend on power-profiles-daemon: the daemon is ordered after multi-user.target, so ordering after it is a boot cycle that makes systemd delete the fan start job";
assert lib.assertMsg (
  lib.hasInfix "StartLimitIntervalSec=0" fanUnit
) "The fan controller must disable the start rate limit so automatic recovery keeps retrying";
assert lib.assertMsg (
  homes.laptop.systemd.user.services ? ryzenadj-laptop
  && !(homes.main.systemd.user.services ? ryzenadj-laptop)
) "RyzenAdj must run only on laptop";
assert lib.assertMsg (
  server.nix.settings.fallback
  && server.services.bootvine.enable
  && server.systemd.services.bootvine-shutdown.wantedBy == [ "shutdown.target" ]
  && server.boot.initrd.systemd.services.bootvine.wantedBy == [ "sysinit.target" ]
) "Predator must survive binary cache outages and keep Bootvine across initrd, boot and shutdown";
assert lib.assertMsg (
  let
    f2b = server.services.fail2ban;
  in
  f2b.enable
  && f2b.maxretry == 3
  && f2b.bantime-increment.enable
  && f2b.jails.sshd.settings.enabled
  && builtins.elem "192.168.1.0/24" f2b.ignoreIP
) "Predator must ban SSH brute force after three failures and keep the LAN trusted";
assert lib.assertMsg (
  server.boot.initrd.luks.devices."crypt-root".allowDiscards
  && server.services.fstrim.enable
) "Predator must discard on its LUKS root and run the fstrim timer";
assert lib.assertMsg (
  server.predator.hermes.enable
  && lib.all (home: home.programs.hermes-agent.enable) workstationHomes
  && lib.all (home: !(home.systemd.user.services ? hermes-agent)) (workstationHomes ++ [ serverHome ])
) "Both desktops need the Hermes CLI; only Predator runs the system gateway";
assert lib.assertMsg (lib.all (home:
  let units = home.systemd.user.services; in
  units ? blood-hex && !(units ? hex) && !(units ? hex-model)
) workstationHomes) "Only Blood Hex should own dictation shortcuts on either workstation";
assert lib.assertMsg (
  lib.all (name: !(server.sops.secrets ? ${name}) && !(serverHome.sops.secrets ? ${name})) [
    "telegram_env"
    "anthropic_grant_api_key"
    "anthropic_console_session"
    "rclone_conf"
  ]
) "Predator must not install workstation secrets";
assert lib.assertMsg (
  lib.all (home:
    home.home.activation ? agentTools
    && home.programs.claude-code.mcpServers ? computer_use
    && home.programs.claude-code.mcpServers ? browser
    && !(home.home.file ? ".t3")
  ) workstationHomes
  && !(serverHome.home.activation ? agentTools)
  && !(serverHome.programs.claude-code.mcpServers ? computer_use)
  && !(serverHome.programs.claude-code.mcpServers ? browser)
  && serverHome.programs.claude-code.settings.hooks == { }
  # Hermes reads the shared skills; sweep still prunes ~/dev/scratch.
  && serverHome.home.file ? ".agents/skills"
  && serverHome.systemd.user.timers ? sweep
  # A file at ~/.t3 stops a saved T3 SSH environment from launching a server.
  && serverHome.home.file ? ".t3"
) "Only workstations may bootstrap the agent apps and desktop MCPs; Predator keeps the skills and sweep and blocks T3's home";
assert lib.assertMsg (lib.all (home: hasHomeTool "context7-account-broker" home)
  (workstationHomes ++ [ serverHome ])) "Every host's MCP inventory needs the Context7 broker";
assert lib.assertMsg (lib.all (home:
  !home.programs.opencode.enable && !(home.xdg.configFile ? "opencode/opencode.json")
) workstationHomes) "OpenCode's chezmoi-owned JSONC must stay canonical; never generate opencode.json";
assert lib.assertMsg (lib.all (home:
  !(home.systemd.user.services ? rclone-nextcloud) && home.xdg.dataFile ? "remoteview/nextcloud.desktop"
) workstationHomes) "Nextcloud must stay on-demand WebDAV, never a FUSE mount that local Trash scans would walk";
assert lib.assertMsg (
  lib.all (name: !(serverHome.home.activation ? ${name})) [ "archPackageCache" "btrfsReclaim" ]
  && !(serverHome.systemd.user.services ? disk-alerts)
) "Arch root maintenance must stay off Predator";
builtins.mapAttrs (_: home: home.activationPackage.drvPath) flake.homeConfigurations
