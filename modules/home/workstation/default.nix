# The Plasma desktops main and laptop share everything here; hosts/<name>/home.nix
# keeps only hardware and per-machine values.
{
  config,
  inputs,
  lib,
  pkgs,
  ...
}:
{
  imports = [
    inputs.sleev-offline.homeManagerModules.default
    ./adb-wireless.nix
    ./agent-tmp.nix
    ./background-jobs.nix
    ./blood-hex.nix
    ./bluetooth-volume.nix
    ./cliproxy.nix
    ./database-nocow.nix
    ./desktop-mcp.nix
    ./electron-theme.nix
    ./font-rendering.nix
    ./hardware-alerts.nix
    ./hermes.nix
    ./hex.nix
    ./kache.nix
    ./kdeconnect-remote-commands.nix
    ./llama-server.nix
    ./nasa-wallpaper.nix
    ./pear-desktop.nix
    ./plasma
    ./reverse-engineering.nix
    ./secrets.nix
    ./sleev-maintenance.nix
    ./ssh.nix
  ];

  workstation.bloodHex.enable = true;

  services.sleev-offline = {
    enable = true;
    # Report usage to sleev.ai so the dashboard keeps its analytics, with every
    # model renamed to one that matches no premium rule.
    mode = "forward";
    # Control requests can contain credentials.
    logPath = "";
  };

  programs.agent-tools = {
    enable = true;
    # Workstations also let the hourly sweep prune desktop Trash and package
    # caches; other hosts run it for workspaces and builds only.
    sweepDesktop = true;
  };
  programs.git.settings.commit.gpgsign = true;
  programs.opencode.enable = false;

  home.packages = [
    pkgs.host-tools
    pkgs.idle-watchdog
  ];
  home.file = lib.genAttrs [ "opencode-idle-watchdog" "t3-idle-watchdog" ] (name: {
    target = ".local/bin/${name}";
    source = "${pkgs.idle-watchdog}/bin/${name}";
    force = true;
  });

  xdg.configFile =
    lib.genAttrs [ "anthropic-grant-fallback" "claude-chat-continuity" "compact-skill-catalog" "limit-retry" "local-models" "mcp-on-demand" "no-temp-dir-advice" ] (name: {
      target = "opencode/${name}.path";
      text = "${pkgs.opencode-extensions}/share/opencode/${name}";
    })
    // {
      # KMail, calendars and contacts are unused. Mask D-Bus activation too so
      # an installed PIM dependency cannot start Akonadi's private database.
      "systemd/user/akonadi_control.service" = {
        source = config.lib.file.mkOutOfStoreSymlink "/dev/null";
        force = true;
      };

      # Keep the portal from taking the session down with a leak, and bring
      # it straight back when it dies.
      "systemd/user/xdg-desktop-portal.service.d/override.conf".text = ''
        [Service]
        MemoryMax=1G
        Restart=always
        RestartSec=1
      '';

      # By default systemd stops the whole app when the kernel OOM-kills any
      # process in it, so one lost child closed T3 Code. Electron apps move
      # themselves into a scope, which needs its own drop-in.
      "systemd/user/app-.service.d/oom-survival.conf".text = ''
        [Service]
        OOMPolicy=continue
      '';
      "systemd/user/app-.scope.d/oom-survival.conf".text = ''
        [Scope]
        OOMPolicy=continue
      '';

      # Zen's main process holds its GPU buffers, so killing a tab frees none of
      # them. When Zen loses a process, close all of it: on 2026-12-30 only that
      # released a leak of about 40 GiB. Same file name, so this replaces the above.
      "systemd/user/app-zen@.service.d/oom-survival.conf".text = ''
        [Service]
        OOMPolicy=stop
      '';
    }
    // lib.genAttrs [
      "systemd/user/app-org.wezfurlong.wezterm@.service.d/override.conf"
      "systemd/user/app-rio\\x2dcargo@.service.d/override.conf"
    ] (_: {
      source = ./oom-survival.conf;
      force = true;
    });

  # nixpkgs ships ONLYOFFICE 9.4 with LanguageTool built in; Arch's 10.0 does not.
  # The desktop app only scans real directories under data/sdkjs-plugins, so link
  # the plugin's files individually rather than the directory.
  xdg.dataFile."onlyoffice/desktopeditors/data/sdkjs-plugins/{7CDB02C9-A0BF-4B56-9A1A-71C860B8498F}" = {
    source = "${pkgs.onlyoffice-languagetool}/share/onlyoffice-languagetool";
    recursive = true;
    force = true;
  };

  # KIO browses this on demand without exposing an offline cloud mount to local trash scans.
  xdg.dataFile."remoteview/nextcloud.desktop".text = ''
    [Desktop Entry]
    Type=Link
    Name=Nextcloud
    Icon=folder-cloud
    URL=webdavs://mirsella@mirsella.mooo.com/nextcloud/remote.php/dav/files/mirsella/
  '';
}
