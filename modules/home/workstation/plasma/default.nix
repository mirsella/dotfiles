{
  config,
  hostName,
  lib,
  pkgs,
  ...
}:
let
  host = config.desktop.plasma;
  inherit (host.screen) width height;

  colorThemeId = scheme: "org.mirsella.${lib.toLower scheme}";
  # Plasma's scheduler applies the appearance settings from a global theme.
  # Install each palette as a whole package: KPackage rejects files linked
  # outside the package directory.
  colorThemes = lib.mapAttrs' (scheme: name:
    let
      id = colorThemeId scheme;
      metadata = builtins.toJSON {
        KPackageStructure = "Plasma/LookAndFeel";
        KPlugin = {
          Id = id;
          Name = name;
        };
      };
    in
    lib.nameValuePair "plasma/look-and-feel/${id}" {
      source = pkgs.runCommand id { } ''
        mkdir -p "$out/contents"
        cat > "$out/metadata.json" <<'EOF'
        ${metadata}
        EOF
        cat > "$out/contents/defaults" <<'EOF'
        [kdeglobals][General]
        ColorScheme=${scheme}

        # KPackage inherits Breeze's splash screen; keep its original theme ID.
        [ksplashrc][KSplash]
        Theme=org.kde.breeze.desktop
        EOF
      '';
    }
  ) {
    BreezeLight = "Breeze Light (Colors Only)";
    BreezeDark = "Breeze Dark (Colors Only)";
  };

  peerLoad = pkgs.writeShellScript "peer-load" ''
    case "$#:''${1-}" in
      0:) set -- ${lib.escapeShellArg host.peerLoadHost} ;;
      1:--all|1:--json) set -- "$1" ${lib.escapeShellArg hostName} ;;
      1:${lib.escapeShellArg hostName}) set -- local ;;
    esac
    exec ${lib.getExe' pkgs.host-tools "peer-load"} "$@"
  '';
  monitorApplet = name:
    pkgs.runCommand "plasma-${name}" { } ''
      mkdir -p "$out/contents/config" "$out/contents/ui"
      cp ${./plasmoids/${name}/metadata.json} "$out/metadata.json"
      cp ${./plasmoids/${name}/main.qml} "$out/contents/ui/main.qml"
      cp ${./plasmoids/Monitor.qml} "$out/contents/ui/Monitor.qml"
      ${lib.optionalString (name == "keyboard-battery") ''
        cp ${./plasmoids/keyboard-battery/BatteryHistory.qml} "$out/contents/ui/BatteryHistory.qml"
        cp ${./plasmoids/keyboard-battery/BatteryTrend.js} "$out/contents/ui/BatteryTrend.js"
      ''}
      cp ${./plasmoids/monitor.xml} "$out/contents/config/main.xml"
    '';
  # plasma-manager writes widget config only at login, and a later GC can drop
  # the store path it pinned. Run the stable home.file link instead.
  localBin = name: "${config.home.homeDirectory}/.local/bin/${name}";
  monitorWidget = name: command: {
    name = "org.mirsella.${name}";
    config = {
      UserBackgroundHints = "StandardBackground";
      General.command = command;
    };
  };

  # Plasma expands each stock I/O graph to at least 192 px, pushing the
  # last widget off the row on smaller screens. Share the rest evenly.
  snap = value: 16 * builtins.floor (value / 16.0 + 0.5);
  ioWidth = lib.max 192 (snap (width / 10.0));
  top = snap (height * 0.46);
  bottom = snap (height * 0.222);
  desktopWidget = column: row: widget:
    desktopSpan column row 1 widget;
  desktopSpan = column: row: span: widget:
    let
      columnStart = index:
        if row == 0 then snap (index * width / 2.0)
        else if index <= 1 then snap (index * 2 * ioWidth)
        else 2 * ioWidth + snap ((index - 1) * (width - 2 * ioWidth) / 4.0);
    in
    widget
    // {
      screen = 0;
      position = {
        horizontal = columnStart column;
        vertical = if row == 0 then 0 else top;
      };
      size = {
        width = columnStart (column + span) - columnStart column;
        height = if row == 0 then top else bottom;
      };
    };

  # Removed widgets linger while the desktop script adds the new ones, so
  # Plasma shifts the new widgets aside and ignores later geometry changes
  # from scripts. Record the intended geometry under a key the folder view
  # never writes; finalizeLayout moves it into place while plasmashell is
  # stopped, and the folder view reads it on the next start.
  widgetGeometry = builtins.listToAttrs (map (widget:
    lib.nameValuePair widget.name [
      widget.position.horizontal
      widget.position.vertical
      widget.size.width
      widget.size.height
    ]) config.programs.plasma.desktop.widgets);
  recordDesktopGeometry = ''
    {
      const desktop = desktops().filter((d) => d.screen === 0)[0];
      const geometry = ${builtins.toJSON widgetGeometry};
      desktop.currentConfigGroup = [];
      desktop.writeConfig("plasmaManagerItemGeometries", desktop.widgets()
        .filter((w) => geometry[w.type])
        .map((w) => "Applet-" + w.id + ":" + geometry[w.type].join(",") + ",0;")
        .join(""));
    }
  '';

  systemMonitor = plugin: title: config: {
    name = "org.kde.plasma.systemmonitor.${plugin}";
    config = lib.recursiveUpdate {
      CurrentPreset = "org.kde.plasma.systemmonitor";
      UserBackgroundHints = "StandardBackground";
      Appearance = {
        chartFace = "org.kde.ksysguard.linechart";
        inherit title;
      };
    } config;
  };

  # The scripting API cannot reach applets inside the system tray, and
  # plasma-manager drops tray item settings; write them into its child groups.
  trayItemSettings = {
    "org.kde.plasma.battery".General.showPercentage = true;
    "org.kde.plasma.bluetooth".General.showNumberOfConnectedDevices = true;
    "org.kde.plasma.volume".General.showVirtualDevices = true;
    "org.kde.plasma.weather".WeatherStation = {
      placeDisplayName = "Fontainebleau, France, FR";
      placeInfo = "Fontainebleau, France, FR|3018074";
      provider = "bbcukmet";
    };
  };
  finalizeLayout = ''
    applets="${config.xdg.configHome}/plasma-org.kde.plasma.desktop-appletsrc"
    # A clean stop saves every applet the scripts created and ends the folder
    # view's own layout saves.
    systemctl --user stop plasma-plasmashell
    # kwriteconfig6 --group arguments for an appletsrc group header.
    groups() { printf '%s' "$1" | sed 's/^\[/--group /; s/\]$//; s/\]\[/ --group /g'; }

    # "<group header> <geometry>" of the recorded desktop widget geometry.
    recorded=$(awk '/^\[/ { group = $0 } sub(/^plasmaManagerItemGeometries=/, "") { print group, $0; exit }' "$applets")
    if [ -z "$recorded" ]; then
      echo "plasma-manager: desktop widget geometry was not recorded; Plasma's placement stays" >&2
    else
      desktop=''${recorded%% *} items=''${recorded#* }
      for key in ItemGeometries-${toString width}x${toString height} ItemGeometriesHorizontal; do
        kwriteconfig6 --file "$applets" $(groups "$desktop") --key "$key" "$items"
      done
      kwriteconfig6 --file "$applets" $(groups "$desktop") --key plasmaManagerItemGeometries --delete
    fi

    # tray PLUGIN GROUP KEY VALUE configures the tray child running PLUGIN.
    tray() {
      item=$(awk -v plugin="plugin=$1" '
        /^\[/ { group = $0 }
        $0 == plugin && group ~ /\]\[Applets\]\[[0-9]+\]\[Applets\]\[[0-9]+\]$/ { print group; exit }
      ' "$applets")
      if [ -z "$item" ]; then
        echo "plasma-manager: tray item $1 not found; its settings were not applied" >&2
        return
      fi
      kwriteconfig6 --file "$applets" $(groups "$item") --group Configuration --group "$2" --key "$3" "$4"
    }
    ${lib.concatStrings (lib.flatten (lib.mapAttrsToList (plugin: groups:
      lib.mapAttrsToList (group: entries:
        lib.mapAttrsToList (key: value: ''
          tray ${plugin} ${group} ${key} ${lib.escapeShellArg (if builtins.isBool value then lib.boolToString value else toString value)}
        '') entries) groups) trayItemSettings))}
    # Start it here rather than through restartServices, which a failed
    # command above would skip, leaving the desktop without a shell.
    systemctl --user start plasma-plasmashell
  '';
in
{
  options.desktop.plasma = {
    screen = {
      width = lib.mkOption {
        type = lib.types.ints.positive;
        description = "Logical width of the primary screen, for the desktop widget grid.";
      };
      height = lib.mkOption {
        type = lib.types.ints.positive;
        description = "Logical height of the primary screen, for the desktop widget grid.";
      };
    };
    cpuTemperature = {
      sensor = lib.mkOption {
        type = lib.types.str;
        description = "KSystemStats sensor for the CPU temperature.";
      };
      label = lib.mkOption {
        type = lib.types.str;
        description = "Legend label for the CPU temperature sensor.";
      };
    };
    rootDisk = lib.mkOption {
      type = lib.types.str;
      description = "Filesystem UUID of the root disk for the disk usage widget.";
    };
    peerLoadHost = lib.mkOption {
      type = lib.types.enum [ "main" "laptop" ];
      description = "SSH alias of the other workstation for peer-load with no arguments.";
    };
  };

  config = {
    # plasma-manager's login runner calls `qdbus`; Arch ships only `qdbus6`.
    home.packages = [ (pkgs.writeShellScriptBin "qdbus" ''exec /usr/bin/qdbus6 "$@"'') ];
    home.file.".local/bin/peer-load" = {
      source = peerLoad;
      force = true;
    };
    home.file.".local/bin/split-keyboard-battery".source =
      pkgs.writeShellScript "split-keyboard-battery" ''
        exec ${pkgs.host-tools}/bin/host-tools keyboard-battery
      '';
    # The chezmoi-owned memory plasmoid and sensor face call these stable paths.
    home.file.".local/bin/plasma-memory-summary" = {
      source = "${pkgs.host-tools}/bin/plasma-memory-summary";
      force = true;
    };
    home.file.".local/bin/plasma-power-summary" = {
      source = "${pkgs.host-tools}/bin/plasma-power-summary";
      force = true;
    };
    xdg.dataFile = lib.listToAttrs (map (name:
      lib.nameValuePair "plasma/plasmoids/org.mirsella.${name}" {
        source = monitorApplet name;
        force = true;
      }
    ) [ "computer-load" "keyboard-battery" ]) // colorThemes // {
      "plasma/plasmoids/org.mirsella.pace".source = pkgs.runCommand "plasma-pace" {
        nativeBuildInputs = [ pkgs.nodejs ];
      } ''
        node ${./plasmoids/pace.test.js} ${./plasmoids/pace/Pace.js} \
          ${../../../../pkgs/host-tools/src/cliproxy/pace/policy-cases.json}
        mkdir -p "$out/contents/ui"
        cp ${./plasmoids/pace}/metadata.json "$out/"
        cp ${./plasmoids/pace}/*.{qml,js} "$out/contents/ui"
        cp -r ${./plasmoids/pace}/shared "$out/contents/ui/"
      '';
    };

    programs.plasma = {
      enable = true;

      workspace = {
        # nasa-wallpaper replaces this image daily.
        wallpaper = "${config.xdg.cacheHome}/nasa-wallpaper/current.jpg";
        wallpaperFillMode = "preserveAspectCrop";
      };

      panels = [
        {
          location = "bottom";
          alignment = "center";
          lengthMode = "fit";
          height = 44;
          floating = true;
          hiding = "dodgewindows";
          widgets = [
            {
              name = "org.kde.plasma.kickoff";
              config.General = {
                compactMode = true;
                systemFavorites = "suspend\\,hibernate\\,reboot\\,shutdown";
              };
            }
            "org.kde.plasma.pager"
            {
              name = "org.kde.plasma.icontasks";
              config.General.launchers = [
                "applications:rio-cargo.desktop"
                "applications:zen.desktop"
                "applications:org.kde.dolphin.desktop"
                "applications:t3code.desktop"
                "applications:com.github.th-ch.youtube-music.desktop"
              ];
            }
            "org.mirsella.pace"
            "org.kde.plasma.marginsseparator"
            {
              systemTray.items = {
                shown = [ "org.kde.plasma.battery" ];
                hidden = [ "org.kde.plasma.weather" ];
                extra = [
                  "org.kde.plasma.brightness"
                  "org.kde.plasma.cameraindicator"
                  "org.kde.plasma.mediacontroller"
                  "org.kde.plasma.keyboardindicator"
                  "org.kde.kscreen"
                  "org.kde.plasma.vault"
                  "org.kde.plasma.printmanager"
                  "org.kde.plasma.clipboard"
                  "org.kde.plasma.notifications"
                  "org.kde.plasma.devicenotifier"
                  "org.kde.plasma.keyboardlayout"
                  "org.kde.plasma.manage-inputmethod"
                  "org.kde.plasma.dwellclicker"
                  "org.kde.kupapplet"
                  "org.kde.plasma.bluetooth"
                  "org.kde.plasma.networkmanagement"
                  "org.kde.plasma.volume"
                  "org.kde.plasma.weather"
                  "org.kde.plasma.battery"
                  "org.kde.kdeconnect"
                ];
              };
            }
            {
              name = "org.kde.plasma.digitalclock";
              config.Appearance = {
                fontWeight = 400;
                showSeconds = "Always";
              };
            }
            "org.kde.plasma.showdesktop"
          ];
        }
      ];

      startup.desktopScript.finalize_layout = {
        # plasma-manager reruns a desktop script only when its JavaScript
        # changes; the hash makes postCommands changes count too.
        text = ''
          // postCommands ${builtins.hashString "sha256" finalizeLayout}
          ${recordDesktopGeometry}
        '';
        postCommands = finalizeLayout;
        # After the panels (2) and wallpaper (3) scripts.
        priority = 4;
      };

      desktop.widgets = [
        (desktopWidget 0 0 {
          name = "org.mirsella.memory";
          config.UserBackgroundHints = "StandardBackground";
        })
        (desktopWidget 1 0 (systemMonitor "cpucore" "Individual Core Usage" {
          # Other sensors use the widget's automatic palette.
          SensorColors.${host.cpuTemperature.sensor} = "255,255,255";
          SensorLabels.${host.cpuTemperature.sensor} = host.cpuTemperature.label;
          Sensors = {
            highPrioritySensorIds = builtins.toJSON [ "cpu/cpu.*/usage" host.cpuTemperature.sensor ];
            lowPrioritySensorIds = builtins.toJSON [
              "cpu/all/usage"
              "cpu/all/averageFrequency"
              host.cpuTemperature.sensor
            ];
            totalSensors = builtins.toJSON [ "cpu/all/usage" ];
          };
          "org.kde.ksysguard.linechart/General" = {
            rangeAutoY = false;
            rangeFromY = 0;
            rangeToY = 100;
          };
        }))
        (desktopSpan 0 1 0.5 (systemMonitor "net" "Network" {
          Appearance.showTitle = true;
          SensorLabels = {
            "network/all/download" = "Down";
            "network/all/upload" = "Up";
          };
          Sensors.highPrioritySensorIds = builtins.toJSON [ "network/all/download" "network/all/upload" ];
        }))
        (desktopSpan 0.5 1 0.5 (systemMonitor "diskactivity" "Disk I/O" {
          Appearance.showTitle = true;
          SensorLabels = {
            "disk/all/write" = "Write";
            "disk/all/read" = "Read";
          };
          Sensors.highPrioritySensorIds = builtins.toJSON [ "disk/all/write" "disk/all/read" ];
        }))
        (desktopWidget 1 1 {
          name = "org.mirsella.pace";
          config.UserBackgroundHints = "StandardBackground";
        })
        (desktopWidget 2 1 (systemMonitor "diskusage" "Disk Usage" {
          updateRateLimit = 60000;
          Appearance = {
            historyAmount = 86400;
            showLegend = true;
            showTitle = false;
          };
          SensorLabels = {
            "disk/${host.rootDisk}/free" = "Free";
            "disk/${host.rootDisk}/usedPercent" = "Used";
          };
          Sensors = {
            highPrioritySensorIds = builtins.toJSON [ "disk/${host.rootDisk}/usedPercent" ];
            lowPrioritySensorIds = "[]";
            totalSensors = "[]";
          };
        }))
        (desktopWidget 3 1 (monitorWidget "computer-load" "${localBin "peer-load"} --json"))
        (desktopWidget 4 1 (monitorWidget "keyboard-battery" (localBin "split-keyboard-battery")))
      ];

      shortcuts = {
        # Meta+Ctrl+arrows quick-tile instead of switching desktops.
        kwin = {
          "Switch One Desktop Down" = [ ];
          "Switch One Desktop Up" = [ ];
          "Switch One Desktop to the Left" = [ ];
          "Switch One Desktop to the Right" = [ ];
          "Window Custom Quick Tile Bottom" = "Meta+Ctrl+Down";
          "Window Custom Quick Tile Left" = "Meta+Ctrl+Left";
          "Window Custom Quick Tile Right" = "Meta+Ctrl+Right";
          "Window Custom Quick Tile Top" = "Meta+Ctrl+Up";
        };
        # Plasma's default also binds Alt+F1.
        plasmashell."activate application launcher" = "Meta";
        # Launchers for the chezmoi-managed entries in ~/.local/share/applications.
        # Konsole's and Ghostty's default Ctrl+Alt+T would take Rio's key.
        "services/net.local.bash.desktop"._launch = "Meta+S";
        "services/rio-cargo.desktop".New = "Ctrl+Alt+T";
        "services/org.kde.konsole.desktop"._launch = [ ];
        "services/com.mitchellh.ghostty.desktop"._launch = [ ];
        # Meta+Esc cancels a Blood Hex dictation, and the app cannot block the keys.
        "services/org.kde.plasma-systemmonitor.desktop"._launch = [ ];
      };

      configFile = {
        kdeglobals.KDE = {
          AutomaticLookAndFeel = true;
          DefaultLightLookAndFeel = colorThemeId "BreezeLight";
          DefaultDarkLookAndFeel = colorThemeId "BreezeDark";
        };

        # Ark prefers libzip, which cannot extract Deflate64 ZIPs. Disabling it
        # lets Ark and Dolphin's Extract actions use the installed 7z backend.
        arkrc.Plugins.disabledPlugins = "kerfuffle_libzip";

        kcminputrc = {
          "Libinput/1133/16505/Logitech G Pro ".PointerAccelerationProfile = 1;
          "Libinput/9610/51/Glorious Model D" = {
            PointerAccelerationProfile = 2;
            ScrollMethod = 0;
          };
        };

        klipperrc.General.MaxClipItems = 1000;

        krunnerrc = {
          General = {
            FreeFloating = true;
            historyBehavior = "ImmediateCompletion";
          };
          Plugins.baloosearchEnabled = true;
          "Plugins/Favorites".plugins = "krunner_services";
        };

        kscreenlockerrc.Daemon = {
          Autolock = false;
          Timeout = 0;
        };

        kxkbrc.Layout = {
          DisplayNames = ",col";
          LayoutDefaultGlobal = 1;
          LayoutList = "us,us";
          Use = true;
          VariantList = ",colemak_dh_iso";
        };

        plasmarc.AdaptiveTransparency.enabled = false;

        powerdevilrc = {
          "AC/Display" = {
            DimDisplayIdleTimeoutSec = 900;
            TurnOffDisplayIdleTimeoutSec = 1800;
            TurnOffDisplayIdleTimeoutWhenLockedSec = 60;
            TurnOffDisplayWhenIdle = true;
          };
          "AC/SuspendAndShutdown" = {
            AutoSuspendAction = 0;
            InhibitLidActionWhenExternalMonitorPresent = false;
          };
          "Battery/Display" = {
            DimDisplayIdleTimeoutSec = 300;
            TurnOffDisplayIdleTimeoutSec = 360;
            TurnOffDisplayIdleTimeoutWhenLockedSec = 60;
          };
          "Battery/SuspendAndShutdown" = {
            InhibitLidActionWhenExternalMonitorPresent = false;
            SleepMode = 3;
          };
          BatteryManagement.BatteryCriticalLevel = 4;
          "LowBattery/Display" = {
            DimDisplayIdleTimeoutSec = 120;
            TurnOffDisplayIdleTimeoutSec = 180;
            TurnOffDisplayIdleTimeoutWhenLockedSec = 60;
            UseProfileSpecificDisplayBrightness = false;
          };
          "LowBattery/Performance".PowerProfile = "power-saver";
          "LowBattery/SuspendAndShutdown" = {
            InhibitLidActionWhenExternalMonitorPresent = false;
            SleepMode = 3;
          };
        };

        kwinrc = {
          # Tiling layouts are keyed by these desktop IDs.
          Desktops = {
            Id_1 = "1bc4a98b-9aa0-4dcb-8003-afd3b178df4c";
            Id_2 = "62394944-6f6a-408a-88c4-aaf4c5e4debe";
            Id_3 = "a0137979-a340-49e5-bc17-7f61aacacead";
            Number = 3;
            Rows = 1;
          };
          # Custom tile layouts for main's two monitors on desktops 1 and 2.
          "Tiling/1bc4a98b-9aa0-4dcb-8003-afd3b178df4c/674468cb-3b8d-4f4c-a3af-d89aa03d152f" = {
            padding = 0;
            tiles = ''{"layoutDirection":"horizontal","tiles":[{"layoutDirection":"vertical","tiles":[{"height":0.24920244567333869},{"height":0.24920244567333869},{"height":0.25079755432666123},{"height":0.2507975543266612}],"width":1}]}'';
          };
          "Tiling/1bc4a98b-9aa0-4dcb-8003-afd3b178df4c/bf6df61f-9e97-424b-9ff9-6554e5472e3f" = {
            padding = 0;
            tiles = ''{"layoutDirection":"horizontal","tiles":[{"width":0.22082088370682418},{"width":0.5473824701543538},{"width":0.231796646138822}]}'';
          };
          "Tiling/62394944-6f6a-408a-88c4-aaf4c5e4debe/674468cb-3b8d-4f4c-a3af-d89aa03d152f" = {
            padding = 0;
            tiles = ''{"layoutDirection":"horizontal","tiles":[{"layoutDirection":"vertical","tiles":[{"height":0.25},{"height":0.25},{"height":0.25},{"height":0.25}],"width":1}]}'';
          };
          "Tiling/62394944-6f6a-408a-88c4-aaf4c5e4debe/bf6df61f-9e97-424b-9ff9-6554e5472e3f".padding = 0;
          "Effect-zoom".UsePatternUpscaler = false;
          NightColor = {
            Active = true;
            NightTemperature = 5000;
          };
          Plugins = {
            helium-attention-silencerEnabled = true;
            synchronizeskipswitcherEnabled = true;
          };
          Wayland.EnablePrimarySelection = false;
          Windows.SeparateScreenFocus = false;
          Windows_HDR = {
            MaxFrameAverage = 0;
            MaxLuminance = 390;
            Reference = 390;
          };
          Xwayland = {
            Scale = 1;
            XwaylandEisNoPromptApps = "xdotool";
          };
        };

        kwinrulesrc = {
          General.Order = "fc9c0a8c-85d7-4dba-a2b6-35075c9f989b";
          "fc9c0a8c-85d7-4dba-a2b6-35075c9f989b" = {
            Description = "Window settings for Qemu-system-x86_64";
            clientmachine = "a1ed95728936";
            desktops = "ae82677a-1d7b-4270-bae3-9bc907533d7a";
            desktopsrule = 3;
            title = "QEMU";
            types = 1;
            wmclass = "qemu Qemu-system-x86_64";
            wmclasscomplete = true;
            wmclassmatch = 1;
          };
        };
      };
    };
  };
}
