{
  config,
  lib,
  pkgs,
  ...
}:
let
  physical = import ../../hosts/predator/disks.nix;
  ssds = builtins.attrValues physical.ssds;
  hdds = builtins.attrValues physical.hdds;
  recipient = "mirsella@protonmail.com";
  # Stagger the HDD long tests on Sunday afternoon.
  hddLongHours = {
    tank1 = "14";
    tank2 = "15";
    tank3 = "13";
    tank4 = "16";
  };
  smartDevice = flags: longHour: device: {
    inherit device;
    options = "${flags} -s (S/../.././12|L/../../7/${longHour})";
  };
  # SMART and ZED share the Cloudflare Email Sending token with Nextcloud, Ente and Beszel.
  mail = pkgs.writeShellApplication {
    name = "storage-mail";
    text = ''
      exec ${pkgs.host-tools}/bin/host-tools storage-mail \
        ${lib.escapeShellArg config.sops.secrets.cloudflare-email.path} \
        ${lib.escapeShellArg recipient} "$@"
    '';
  };
  alert = pkgs.writeShellApplication {
    name = "smartd-mail-alert";
    text = ''
      exec ${pkgs.host-tools}/bin/host-tools smart-alert \
        ${lib.escapeShellArg config.sops.secrets.cloudflare-email.path} \
        ${lib.escapeShellArg recipient}
    '';
  };
  capacityConfig = {
    zfs = "${config.boot.zfs.package}/bin/zfs";
    pools = builtins.attrNames (import ../../disko.nix).disko.devices.zpool;
    warning_percent = 75;
    critical_percent = 90;
    root_filesystem = {
      warning_percent = 70;
      critical_percent = 90;
    };
    reminder_hours = 24;
    key_file = config.sops.secrets.cloudflare-email.path;
    inherit recipient;
  };
in
{
  environment.systemPackages = [ pkgs.smartmontools ];

  systemd.services.nixos-upgrade = {
    environment = {
      UPGRADE_MAIL_KEY_FILE = config.sops.secrets.cloudflare-email.path;
      UPGRADE_MAIL_RECIPIENT = recipient;
    };
    serviceConfig = {
      StateDirectory = "predator-upgrade";
      StateDirectoryMode = "0700";
    };
  };

  services.smartd = {
    enable = true;
    extraOptions = [ "--savestates=/var/lib/smartd/" ];
    autodetect = false;
    # Mail through Cloudflare Email Sending instead of the module's wall callback.
    notifications.wall.enable = false;
    notifications.mail.enable = false;
    # Avoid toggling vendor-specific offline collection.
    # Missing data disks must not stop health monitoring of available disks.
    defaults.monitored = "-a -d sat -d removable -S on -m <nomailer> -M daily -M exec ${lib.getExe alert}";
    devices = [
      # The Hynix raw counters can change while their normalized values stay
      # at 100. Log reserve usage; mail on new errors or retired blocks.
      (smartDevice "-R 5! -R 179 -R 187! -R 198! -R 199! -W 0,0,80" "13" physical.ssds.root)
      # Ignore the BX500's latched temperature failure, not live 80°C alerts.
      (smartDevice "-i 194 -W 0,0,80" "13" physical.ssds.fast)
    ]
      ++ lib.mapAttrsToList (name: device:
        smartDevice "-W 0,0,55" hddLongHours.${name} device
      ) physical.hdds;
  };

  systemd.services.smartd = {
    wants = [ "network-online.target" ];
    after = [ "network-online.target" "sops-install-secrets.service" ];
    serviceConfig = {
      StateDirectory = "smartd";
      StateDirectoryMode = "0700";
      Restart = "on-failure";
      RestartSec = "1min";
    };
  };
  # Add "failure-alert@%n.service" to a unit's OnFailure to email its recent log.
  systemd.services."failure-alert@" = {
    description = "Email the failure of %i";
    wants = [ "network-online.target" ];
    after = [ "network-online.target" "sops-install-secrets.service" ];
    path = [ config.systemd.package ];
    serviceConfig.Type = "oneshot";
    scriptArgs = "%i";
    script = ''
      {
        echo "$1 failed on Predator. Recent log:"
        echo
        journalctl --unit="$1" --lines=40 --no-pager --output=short-iso
      } | ${lib.getExe mail} "Predator: $1 failed"
    '';
  };
  systemd.services.zfs-capacity-alerts = {
    description = "Email root filesystem and ZFS pool capacity warnings";
    wants = [ "network-online.target" ];
    after = [ "network-online.target" "sops-install-secrets.service" "zfs-import.target" ];
    serviceConfig = {
      Type = "oneshot";
      ExecStart = "${pkgs.host-tools}/bin/host-tools zfs-capacity /etc/zfs-capacity.json";
      StateDirectory = "zfs-capacity-alerts";
      StateDirectoryMode = "0700";
      UMask = "0077";
      TimeoutStartSec = "2min";
      ProtectSystem = "strict";
      ProtectHome = true;
      PrivateTmp = true;
      NoNewPrivileges = true;
    };
    restartTriggers = [ config.environment.etc."zfs-capacity.json".source ];
  };
  systemd.timers.zfs-capacity-alerts = {
    wantedBy = [ "timers.target" ];
    timerConfig = {
      OnCalendar = "*:0/5";
      RandomizedDelaySec = "30s";
      Persistent = true;
    };
  };

  services.zfs.zed = {
    # The callback sends directly through Cloudflare Email Sending, without a local MTA.
    enableMail = false;
    settings = {
      ZED_EMAIL_ADDR = [ recipient ];
      ZED_EMAIL_PROG = lib.getExe mail;
      ZED_EMAIL_OPTS = "'@SUBJECT@'";
      ZED_NOTIFY_DATA = true;
      ZED_NOTIFY_INTERVAL_SECS = 3600;
    };
  };
  # ZED's data handler also works for individual I/O and checksum error events.
  environment.etc = lib.genAttrs [ "zfs/zed.d/io-notify.sh" "zfs/zed.d/checksum-notify.sh" ] (_: {
    source = "${config.boot.zfs.package}/etc/zfs/zed.d/data-notify.sh";
  }) // {
    "zfs-capacity.json".text = builtins.toJSON capacityConfig;
  };
  systemd.services.zfs-zed = {
    wants = [ "network-online.target" ];
    after = [ "network-online.target" "sops-install-secrets.service" ];
    restartTriggers = [ config.environment.etc."zfs/zed.d/zed.rc".source ];
  };

  services.beszel.hub = {
    enable = true;
    environment.APP_URL = "https://mirsella.mooo.com/beszel";
    environmentFile = config.sops.secrets.beszel-heartbeat.path;
  };
  services.beszel.agent = {
    enable = true;
    environment.LISTEN = "127.0.0.1:45876";
    # The native ZFS collector discovers pools and datasets, including legacy mounts.
    extraPath = [ config.boot.zfs.package ];
    smartmon.enable = true;
    # Beszel scans whole disks; partition-only permissions do not cover them.
    smartmon.deviceAllow = ssds ++ hdds;
    environment.KEY = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIO6dTO3k45VaN7Xjt4cKpNF2Fw5TvZEoMW+pmgTjqk6A";
  };
  systemd.services.beszel-agent.serviceConfig.DeviceAllow = [ "/dev/zfs rw" ];

  sops.secrets.beszel-heartbeat = {
    sopsFile = ../../secrets/beszel.yaml;
    key = "heartbeat_env";
    restartUnits = [ "beszel-hub.service" ];
  };
  sops.secrets.beszel-superuser = {
    sopsFile = ../../secrets/beszel.yaml;
    key = "superuser_password";
  };
  sops.secrets.cloudflare-email.restartUnits = [ "beszel-setup.service" ];

  # PocketBase has no declarative NixOS options for SMTP, users or systems.
  systemd.services.beszel-setup = {
    description = "Converge Beszel hub settings, account and system";
    wantedBy = [ "multi-user.target" ];
    requires = [
      "beszel-hub.service"
      "sops-install-secrets.service"
    ];
    after = [
      "beszel-hub.service"
      "sops-install-secrets.service"
    ];
    serviceConfig = {
      Type = "oneshot";
      # sops-nix uses try-restart, so successful setup must remain active.
      RemainAfterExit = true;
      ExecStart = "${pkgs.host-tools}/bin/host-tools beszel-setup ${config.sops.secrets.beszel-superuser.path} ${config.sops.secrets.cloudflare-email.path} ${recipient}";
    };
  };
}
