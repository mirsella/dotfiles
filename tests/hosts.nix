# Evaluate the installed hardware layouts and host-role boundaries.
flake:
let
  inherit (flake.inputs.nixpkgs) lib;
  hosts = lib.mapAttrs (_: host: host.config) flake.nixosConfigurations;
  desktops = { inherit (hosts) main laptop; };
  server = hosts.predator;
  main = hosts.main;
  laptop = hosts.laptop;
  cooling = main.systemd.units."fancontrol.service";
  workstationHomes = lib.concatMap (name: [
    desktops.${name}.home-manager.users.mirsella
    flake.homeConfigurations.${name}.config
  ]) (builtins.attrNames desktops);
  hasHomeTool = name: home: lib.any (pkg: lib.getName pkg == name) home.home.packages;
  workstationTools = [ "julia" "openjdk" "kotlin" "mermaid-cli" ];
in
assert lib.assertMsg (lib.all (name:
  lib.all (hasHomeTool name) (map (host: host.home-manager.users.mirsella) (builtins.attrValues desktops))
  && !hasHomeTool name server.home-manager.users.mirsella
) workstationTools) "The NixOS workstation language and diagram tools must stay off Predator";
assert lib.assertMsg (lib.all (home:
  let
    debug = home.xdg.configFile."systemd/user/plasma-plasmashell.service.d/90-shutdown-debug.conf".text;
  in
  lib.hasInfix "TimeoutStopFailureMode=abort\n" debug
  && lib.hasInfix "TimeoutAbortSec=10s\n" debug
) workstationHomes
  && !(server.home-manager.users.mirsella.xdg.configFile ? "systemd/user/plasma-plasmashell.service.d/90-shutdown-debug.conf")
) "Workstations must retain the temporary Plasma shutdown diagnostics without adding desktop settings to Predator";
assert lib.assertMsg (lib.all (name:
  let
    peer = { main = "laptop"; laptop = "main"; }.${name};
  in
  lib.all (home:
    home.desktop.plasma.peerLoadHost == peer
    && home.home.file ? ".local/bin/peer-load"
  ) [
    desktops.${name}.home-manager.users.mirsella
    flake.homeConfigurations.${name}.config
  ]
) (builtins.attrNames desktops)
  && !(server.home-manager.users.mirsella.home.file ? ".local/bin/peer-load")
) "Workstation load checks must default to the other desktop and stay off Predator";
assert lib.assertMsg (lib.all (home:
  let
    widgets = home.programs.plasma.desktop.widgets;
    hasWidget = name: lib.any (widget:
      let
        # Plasma keeps this until the next login, so it must run a Home
        # Manager link that activations repoint, not a store path GC can drop.
        executable = lib.head (lib.splitString " " widget.config.General.command);
      in
      widget.name == "org.mirsella.${name}"
      && home.home.file ? ${lib.removePrefix "${home.home.homeDirectory}/" executable}
    ) widgets && home.xdg.dataFile ? "plasma/plasmoids/org.mirsella.${name}";
  in
  hasWidget "computer-load"
  && hasWidget "keyboard-battery"
  && !(lib.any (widget: widget.name == "com.github.zren.commandoutput") widgets)
) workstationHomes) "Workstations must use separate native computer load and keyboard battery widgets";
assert lib.assertMsg (lib.all (home:
  home.systemd.user.services.nasa-wallpaper.Service.Type == "oneshot"
  && lib.any (lib.hasInfix "/bin/host-tools nasa-wallpaper") home.systemd.user.services.nasa-wallpaper.Service.ExecStart
  && home.systemd.user.services.nasa-wallpaper.Unit.After == [ "plasma-plasmashell.service" ]
  && home.systemd.user.timers.nasa-wallpaper.Unit.PartOf == [ "graphical-session.target" ]
  && home.systemd.user.timers.nasa-wallpaper.Install.WantedBy == [ "graphical-session.target" ]
  && home.systemd.user.timers.nasa-wallpaper.Timer.OnUnitInactiveSec == "1h"
) workstationHomes
  && !(server.home-manager.users.mirsella.systemd.user.services ? nasa-wallpaper)
) "NASA wallpapers must update only in workstation graphical sessions using the compiled updater";
assert lib.assertMsg (lib.all (home:
  home.systemd.user.services.hex.Install.WantedBy == [ "graphical-session.target" ]
  && lib.elem flake.packages.x86_64-linux.hex home.home.packages
  && home.systemd.user.services.hex.Service.ExecStart == [ "${flake.packages.x86_64-linux.hex}/bin/hex service" ]
  && home.systemd.user.services.hex.Service.Type == "notify"
  && lib.hasInfix "hex-settings sync --no-capture" home.systemd.user.services.hex.Service.ExecStartPre
  && home.systemd.user.services.hex-model.Unit.Wants == [ "hex.service" ]
  && !(home.systemd.user.services.hex-model.Unit ? Requires)
  && lib.elem "hex.service" home.systemd.user.services.hex-model.Unit.PartOf
  && lib.any (lib.hasInfix "/bin/host-tools hex-model --hex ") home.systemd.user.services.hex-model.Service.ExecStart
  && lib.hasInfix "Hidden=true" home.xdg.configFile."autostart/anomaly.hex.desktop".text
) workstationHomes
  && !(server.home-manager.users.mirsella.systemd.user.services ? hex)
) "Hex must autostart only on workstations, with one login owner and the Nix-owned executable";
assert lib.assertMsg (lib.all (
  home:
  let
    kache = home.home.file.".local/bin/kache".source;
  in
  home.systemd.user.services.kache.Service.ExecStart == [ "${kache} daemon run" ]
) workstationHomes) "Cargo's managed kache wrapper must match the daemon binary";
assert lib.assertMsg (lib.all (host: host.nix.settings.fallback) (builtins.attrValues hosts))
  "Optional binary cache outages must not abort NixOS builds";
assert lib.assertMsg (lib.all (host:
  host.services.bootvine.enable
  && builtins.elem host.services.bootvine.package host.systemd.packages
  && host.systemd.services.bootvine.wantedBy == [ "sysinit.target" ]
  && host.systemd.services.bootvine-shutdown.wantedBy == [ "shutdown.target" ]
  && builtins.elem host.services.bootvine.package host.boot.initrd.systemd.packages
  && host.boot.initrd.systemd.services.bootvine.wantedBy == [ "sysinit.target" ]
) (builtins.attrValues hosts))
  "Bootvine must cover initrd, normal boot and shutdown on every NixOS host";
assert lib.assertMsg (
  builtins.attrNames flake.nixosModules == [
    "laptop"
    "main"
    "predator"
  ]
  &&
    builtins.attrNames flake.nixosConfigurations == [
      "laptop"
      "main"
      "predator"
    ]
  &&
    builtins.attrNames flake.homeConfigurations == [
      "laptop"
      "main"
    ]
  && lib.all (name: desktops.${name}.networking.hostName == name) [
    "main"
    "laptop"
  ]
) "Host discovery must select the correct hostname and standalone workstation homes";
assert lib.assertMsg (
  !server.services.desktopManager.plasma6.enable
  && !server.services.displayManager.sddm.enable
  && !server.hardware.cpu.amd.ryzen-smu.enable
  && lib.all (
    c:
    c.services.desktopManager.plasma6.enable
    && c.services.displayManager.sddm.enable
    && c.services.pipewire.enable
    && c.services.power-profiles-daemon.enable
    && !c.services.nextcloud.enable
    && !c.services.immich.enable
    && !c.boot.lanzaboote.enable
  ) (builtins.attrValues desktops)
) "Desktop and server roles must remain separate";
assert lib.assertMsg (
  laptop.services.fprintd.enable
  && laptop.security.pam.services.kde-fingerprint.fprintAuth
  && !laptop.security.pam.services.kde.fprintAuth
  && lib.hasInfix "Fingerprint=true" laptop.environment.etc."xdg/kscreenlockerrc".text
  &&
    lib.all (host: !host.services.fprintd.enable && !(host.environment.etc ? "xdg/kscreenlockerrc"))
      [
        main
        server
      ]
) "Only laptop must enable fingerprint unlock, alongside Plasma's separate password authenticator";
assert lib.assertMsg (
  server.predator.hermes.enable
  && lib.all (
    c:
    lib.all (name: !(builtins.hasAttr name c.systemd.services)) [
      "hermes-agent"
      "hermes-browser-control"
      "camofox-browser"
      "hermes-network-isolation"
    ]
  ) (builtins.attrValues desktops)
) "Hermes and its browser must stay on Predator";
assert lib.assertMsg (
  builtins.elem "nct6775" main.boot.kernelModules
  && lib.hasInfix "ExecStopPost=" cooling.text
  && lib.hasInfix "fan-control automatic" cooling.text
  && lib.hasInfix "fan-control run " cooling.text
  && lib.hasInfix "Type=notify-reload" cooling.text
  && lib.hasInfix "WatchdogSec=10s" cooling.text
  && lib.hasInfix "WatchdogSignal=SIGKILL" cooling.text
  && lib.hasInfix "Restart=always" cooling.text
  && !(main.systemd.units ? "fan-profile-watch.service")
  &&
    lib.all
      (
        host:
        !(host.systemd.units ? "fancontrol.service") && !(host.systemd.units ? "fan-profile-watch.service")
      )
      [
        laptop
        server
      ]
) "Only main may run the single Rust CPU/GPU fan service, with independent motherboard automatic recovery and a watchdog";
assert lib.assertMsg (
  lib.all (
    unit:
    !lib.hasInfix "power-profiles-daemon" (
      lib.concatStrings (lib.filter (line: !(lib.hasPrefix "#" line)) (lib.splitString "\n" unit.text))
    )
  ) [ cooling ]
) "Fan units must not depend on power-profiles-daemon: the daemon is itself ordered after multi-user.target, so ordering after it is a boot ordering cycle that makes systemd delete the fan start jobs";
assert lib.assertMsg (
  lib.hasInfix "StartLimitIntervalSec=0" cooling.text
) "The fan controller must disable the start rate limit so automatic recovery keeps retrying";
assert lib.assertMsg (
  let
    off = main.systemd.units."main-rgb.service";
    resumeTargets = [
      "suspend.target"
      "hibernate.target"
      "hybrid-sleep.target"
      "suspend-then-hibernate.target"
    ];
    detectors = (lib.importJSON main.environment.etc."main-rgb/OpenRGB.json".source).Detectors.detectors;
  in
  main.hardware.i2c.enable
  && lib.elem "i2c-piix4" main.boot.kernelModules
  && off.wantedBy == [ "graphical.target" ] ++ resumeTargets
  && lib.hasInfix "After=${lib.concatStringsSep " " resumeTargets}" off.text
  && detectors."ASUS Aura Motherboard" == false
  && detectors."Glorious Model D / D-" == false
  && detectors."Wooting 60HE+" == false
  && lib.all (text: lib.hasInfix text off.text) [
    "Type=oneshot"
    "--device \"Corsair Vengeance RGB Pro DDR4\""
    "--mode \"Color Pulse\" --color 000000,000000 --brightness 0"
    "--match \"ASUS Aura LED Controller\" set sync color off"
    "WorkingDirectory=/var/lib/main-rgb"
    "/etc/main-rgb/OpenRGB.json /var/lib/main-rgb/OpenRGB.json"
  ]
  && lib.all (text: !(lib.hasInfix text off.text)) [
    "Rainbow"
    "--mode Custom"
    "ExecStart=-"
    "ExecStop"
    "RemainAfterExit="
  ]
  && lib.all (host: !(host.systemd.units ? "main-rgb.service")) [ laptop server ]
) "Only main may configure RAM/Aura lighting, applying saved zero brightness only at boot and after wake";
assert lib.assertMsg (
  laptop.hardware.cpu.amd.ryzen-smu.enable
  && laptop.systemd.services ? ryzenadj-laptop
  && !(main.systemd.services ? ryzenadj-laptop)
  && !(laptop.home-manager.users.mirsella.systemd.user.services ? ryzenadj-laptop)
  && flake.homeConfigurations.laptop.config.systemd.user.services ? ryzenadj-laptop
  && !(flake.homeConfigurations.main.config.systemd.user.services ? ryzenadj-laptop)
) "RyzenAdj must run only on laptop, once as a system service on NixOS or a user service on Arch";
assert lib.assertMsg (
  lib.toList laptop.systemd.services.ryzenadj-laptop.serviceConfig.StateDirectory == [ "ryzenadj-laptop" ]
  && lib.toList flake.homeConfigurations.laptop.config.systemd.user.services.ryzenadj-laptop.Service.StateDirectory == [ "ryzenadj-laptop" ]
  && lib.any (package: lib.getName package == "power-profiles-daemon") laptop.systemd.services.ryzenadj-laptop.path
) "RyzenAdj recovery must retain its cooldown across restarts and have powerprofilesctl available";
assert lib.assertMsg (
  !(server.systemd.services ? opencode)
  && !(server.home-manager.users.mirsella.systemd.user.services ? opencode)
  && !(server.sops.secrets ? telegram_env)
  && !(server.sops.secrets ? opencode_server)
  && !(server.sops.secrets ? anthropic_grant_api_key)
) "Predator must not run the OpenCode unit or install workstation service secrets";
assert lib.assertMsg (lib.all
  (
    c:
    c.services.fail2ban.enable
    && c.services.fail2ban.maxretry == 3
    && c.services.fail2ban.bantime == "1m"
    && c.services.fail2ban.bantime-increment.enable
    && c.services.fail2ban.bantime-increment.maxtime == "1w"
    &&
      c.services.fail2ban.bantime-increment.formula
      == "ban.Time * (1 if ban.Count <= 0 else 5 * (1 << (ban.Count - 1)))"
    && c.services.fail2ban.jails.DEFAULT.settings.findtime == "10m"
    && c.services.fail2ban.jails.sshd.settings.enabled
    && builtins.elem "192.168.1.0/24" c.services.fail2ban.ignoreIP
  )
  (builtins.attrValues hosts)
) "Every host must ban SSH brute force after three failures and keep the LAN trusted";
assert lib.assertMsg (lib.all
  (
    name:
    let
      home = desktops.${name}.home-manager.users.mirsella;
      arch = flake.homeConfigurations.${name}.config;
    in
    home.programs.git.settings.user.signingkey == arch.programs.git.settings.user.signingkey
    && home.sops.secrets != { }
    && desktops.${name}.sops.secrets == { }
  )
  [
    "main"
    "laptop"
  ]
) "Desktop homes must share Git signing keys and install secrets only through Home Manager";
assert lib.assertMsg (
  lib.all (home:
    home.sops.secrets.codexbar_config.path == "${home.home.homeDirectory}/.config/codexbar/shared-config.json"
    && home.sops.secrets.codexbar_config.mode == "0600"
    && home.sops.secrets.codexbar_config.key == "config_json"
    && home.home.file.".local/bin/codexbar".force
    && home.home.file.".local/bin/codexbar".source == lib.getExe flake.packages.x86_64-linux.codexbar-cli
  ) workstationHomes
  && !(server.home-manager.users.mirsella.sops.secrets ? codexbar_config)
) "CodexBar must keep its shared snapshot and launcher on workstations only";
assert lib.assertMsg
  (lib.all (
    home:
    !(home.systemd.user.services ? rclone-nextcloud)
    && !(home.sops.secrets ? davfs2_secrets)
    && home.sops.secrets.rclone_conf.path == "${home.home.homeDirectory}/.config/rclone/rclone.conf"
    && lib.hasInfix "Type=Link\n" home.xdg.dataFile."remoteview/nextcloud.desktop".text
    &&
      lib.hasInfix "URL=webdavs://mirsella@mirsella.mooo.com/nextcloud/remote.php/dav/files/mirsella/"
        home.xdg.dataFile."remoteview/nextcloud.desktop".text
  ) workstationHomes)
  "Nextcloud must use on-demand Dolphin WebDAV and direct rclone access, never an automatic FUSE mount";
assert lib.assertMsg
  (lib.all (
    home:
    !(home.sops.secrets ? opencode_server)
    && !(home.systemd.user.services ? opencode)
  ) workstationHomes)
  "Workstations must not configure the retired shared OpenCode server";
assert lib.assertMsg (lib.all (
  home: lib.hasPrefix "/nix/store/" (builtins.head home.systemd.user.services.kache.Service.ExecStart)
) workstationHomes) "kache must run from the flake package on NixOS and Arch workstations";
assert lib.assertMsg
  (lib.all (
    home:
    lib.all
      (
        directory:
        home.xdg.configFile."opencode/${directory}".source
        == "${flake.packages.x86_64-linux.opencode-extensions}/share/opencode/${directory}"
      )
      [
        "plugins"
        "chunks"
      ]
  ) workstationHomes
  && !(server.home-manager.users.mirsella.xdg.configFile ? "opencode/plugins")
  && !(server.home-manager.users.mirsella.xdg.configFile ? "opencode/chunks"))
  "Home Manager must install the compiled OpenCode extensions on workstations only";
assert lib.assertMsg
  (
    let
      serverHome = server.home-manager.users.mirsella;
    in
    lib.all (
      home:
      home.home.activation ? agentTools
      && home.home.file ? ".local/bin/t3-settings"
      && lib.elem home.programs.agent-tools.package home.home.packages
    ) workstationHomes
    && !(serverHome.home.activation ? agentTools)
    && !(serverHome.home.file ? ".local/bin/t3-settings")
    && !(lib.elem serverHome.programs.agent-tools.package serverHome.home.packages)
    # Hermes reads the shared skills; sweep still prunes ~/dev/scratch.
    && serverHome.home.file ? ".agents/skills"
    && serverHome.systemd.user.timers ? sweep
    # A file at ~/.t3 stops a saved T3 SSH environment from launching a server.
    && serverHome.home.file ? ".t3"
    && lib.all (home: !(home.home.file ? ".t3")) workstationHomes
  )
  "Only workstations may bootstrap OpenCode, Codex, Claude Code and T3; Predator keeps the skills and sweep and blocks T3's home";
assert lib.assertMsg
  (lib.all (
    home:
    home.home.file.".local/bin/opencode-idle-watchdog".source
    == "${flake.packages.x86_64-linux.idle-watchdog}/bin/opencode-idle-watchdog"
    && home.home.file.".local/bin/t3-idle-watchdog".source
    == "${flake.packages.x86_64-linux.idle-watchdog}/bin/t3-idle-watchdog"
  ) workstationHomes)
  "Home Manager must install the workstation watchdogs on both operating systems";
assert lib.assertMsg (
  let
    serverHome = server.home-manager.users.mirsella;
    serverClaude = serverHome.programs.claude-code;
  in
  lib.all (
    home: home.programs.claude-code.mcpServers ? computer_use && home.programs.claude-code.mcpServers ? browser
  ) workstationHomes
  && !(serverClaude.mcpServers ? computer_use)
  && !(serverClaude.mcpServers ? browser)
  && serverClaude.settings.hooks == { }
  && !(serverHome.home.file ? ".claude/skills/browser-automation")
  # Codex's local marketplace installs the plugin from here; Predator has no Codex.
  && lib.all (home: home.home.file ? ".local/share/browser-mcp/current") workstationHomes
  && !(serverHome.home.file ? ".local/share/browser-mcp/current")
) "Desktop Computer Use and the browser must stay off Predator";
assert lib.assertMsg (lib.all (
  home: hasHomeTool "context7-account-broker" home
    && lib.hasSuffix "/bin/context7-account-broker" home.home.file.".local/bin/context7-account-broker".source
) (workstationHomes ++ [ server.home-manager.users.mirsella ])) "Every host's MCP inventory needs the Context7 broker";
assert lib.assertMsg
  (lib.all (
    home:
    let
      leanreaSkill = home.home.file.".config/opencode/skills/leanrea";
    in
    !home.programs.opencode.enable
    && !(builtins.hasAttr "opencode/opencode.json" home.xdg.configFile)
    && lib.elem flake.packages.x86_64-linux.leanrea home.home.packages
    && lib.elem flake.packages.x86_64-linux.hermes-dec home.home.packages
    && lib.elem flake.packages.x86_64-linux.electron-fuses home.home.packages
    && leanreaSkill.source == "${flake.packages.x86_64-linux.leanrea}/share/leanrea"
    && leanreaSkill.recursive
  ) workstationHomes)
  "Workstations must keep OpenCode JSONC canonical and install leanrea, hermes-dec and electron-fuses without generating opencode.json";
assert lib.assertMsg
  (
    lib.all (
      home:
      let
        watch = home.systemd.user.services.electron-theme-watch;
      in
      lib.hasPrefix "${flake.packages.x86_64-linux.host-tools}/bin/host-tools theme-watch --dconf /nix/store/" (
        builtins.head watch.Service.ExecStart
      )
      && watch.Service.Restart == "on-failure"
      && !(watch.Service ? ExecStopPost)
      && lib.hasSuffix "setGtkTheme s Adwaita" watch.Service.ExecStartPre
      && lib.elem "plasma-kded6.service" watch.Unit.After
      && !(home.systemd.user.services ? electron-gtk-style)
    ) workstationHomes
    && !(server.home-manager.users.mirsella.systemd.user.services ? electron-theme-watch)
    && !(server.home-manager.users.mirsella.systemd.user.services ? electron-gtk-style)
  )
  "Plasma workstations must select Adwaita in the theme watcher without nudges or a separate style service; headless servers must run neither";
assert lib.assertMsg (lib.all
  (
    name:
    let
      nixosHome = desktops.${name}.home-manager.users.mirsella;
      archHome = flake.homeConfigurations.${name}.config;
    in
    !(lib.elem flake.packages.x86_64-linux.opencode nixosHome.home.packages)
    && !(lib.elem flake.packages.x86_64-linux.opencode archHome.home.packages)
    && !(nixosHome.systemd.user.services ? opencode)
  )
  [
    "main"
    "laptop"
  ]
) "The retired shared OpenCode service must be gone on every workstation";
assert lib.assertMsg (lib.all
  (
    config:
    let
      luks = config.boot.initrd.luks.devices;
      expected =
        name: partlabel:
        luks.${name}.device == "/dev/disk/by-partlabel/${partlabel}"
        && luks.${name}.allowDiscards
        && luks.${name}.crypttabExtraOpts == [ "tpm2-device=auto" ];
    in
    expected "cryptroot" "nixos-root"
    && expected "cryptswap" "nixos-swap"
    && config.boot.resumeDevice == "/dev/mapper/cryptswap"
    && config.fileSystems."/".device == "/dev/mapper/cryptroot"
    && config.fileSystems."/".fsType == "xfs"
    && builtins.map (s: s.device) config.swapDevices == [ "/dev/mapper/cryptswap" ]
    && config.services.fstrim.enable
    && builtins.elem "hibernate.compressor=lzo" config.boot.kernelParams
  )
  (builtins.attrValues desktops)
) "The desktops must be TPM2-unlocked XFS with LUKS-backed hibernation";
assert lib.assertMsg (
  server.boot.initrd.luks.devices."crypt-root".allowDiscards
  && server.services.fstrim.enable
) "Predator must discard on its LUKS root and run the fstrim timer";
assert lib.assertMsg (
  lib.all (
    name:
    let
      home = flake.homeConfigurations.${name}.config;
      service = home.systemd.user.services.disk-alerts;
      timer = home.systemd.user.timers.disk-alerts;
    in
    lib.hasInfix "/bin/host-tools disk-alerts /" (builtins.head service.Service.ExecStart)
    && lib.toList service.Service.StateDirectory == [ "disk-alerts" ]
    && timer.Timer.OnUnitInactiveSec == "5min"
    && timer.Install.WantedBy == [ "timers.target" ]
    && !(desktops.${name}.home-manager.users.mirsella.systemd.user.services ? disk-alerts)
  ) [ "main" "laptop" ]
  && !(server.home-manager.users.mirsella.systemd.user.services ? disk-alerts)
) "Arch workstations must monitor disk and Btrfs allocation pressure without running it on XFS hosts";
assert lib.assertMsg (lib.all (name:
  let
    arch = flake.homeConfigurations.${name}.config;
    nixos = desktops.${name}.home-manager.users.mirsella;
    activation = arch.home.activation.archPackageCache.data;
  in
  arch.xdg.dataFile."arch-package-cache/paccache.conf".text == ''
    [Service]
    EnvironmentFile=
    Environment=PACCACHE_ARGS=--keep=1
  ''
  && lib.hasInfix "/usr/bin/sudo -n /usr/bin/install -Dm644" activation
  && lib.hasInfix "/etc/systemd/system/paccache.service.d/50-home-manager.conf" activation
  && lib.hasInfix "enable --now paccache.timer" activation
  && !(arch.systemd.user.timers ? paccache)
  && !(nixos.home.activation ? archPackageCache)
  && !(nixos.xdg.dataFile ? "arch-package-cache/paccache.conf")
) [ "main" "laptop" ])
  "Only Arch homes must configure the native root paccache timer to keep one cached version";
assert lib.assertMsg (lib.all (name:
  let
    arch = flake.homeConfigurations.${name}.config;
    nixos = desktops.${name}.home-manager.users.mirsella;
    activation = arch.home.activation.btrfsReclaim.data;
  in
  lib.hasInfix "allocation/data/dynamic_reclaim - - - - 1"
    arch.xdg.dataFile."btrfs-reclaim/tmpfiles.conf".text
  && lib.hasInfix "allocation/data/periodic_reclaim - - - - 1"
    arch.xdg.dataFile."btrfs-reclaim/tmpfiles.conf".text
  && lib.hasInfix "/etc/tmpfiles.d/btrfs-reclaim.conf" activation
  && lib.hasInfix "systemd-tmpfiles --create" activation
  && !(nixos.home.activation ? btrfsReclaim)
) [ "main" "laptop" ])
  "Only Arch homes must enable Btrfs dynamic and periodic data reclaim";
{
  nixos = builtins.mapAttrs (_: c: c.system.build.toplevel.drvPath) desktops;
  arch = builtins.mapAttrs (_: home: home.activationPackage.drvPath) flake.homeConfigurations;
}
