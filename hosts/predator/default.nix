{ config, lib, pkgs, inputs, ... }:
{
  imports = [
    ./boot.nix
    ./lid-screen.nix
    ./storage-alerts.nix
    ./trash.nix
    ./hermes
    ./cliproxy.nix
    ./messaging-mcp.nix
    ../../modules/nixos/healthchecks.nix
    ../../modules/nixos/storage.nix
    ../../modules/nixos/caddy.nix
    ../../modules/nixos/nextcloud.nix
    ../../modules/nixos/immich.nix
    ../../modules/nixos/ente.nix
    ../../modules/nixos/backups.nix
    ../../modules/nixos/monitoring.nix
  ];

  predator.hermes.enable = true;
  predator.hermes.messaging = true;

  nixpkgs.overlays = [ inputs.nix-cachyos-kernel.overlays.pinned ];

  # Root-only post-quantum identity; see docs/local-operations.md#age-identities.
  sops.age.keyFile = "/var/lib/sops-nix/key.txt";
  sops.age.sshKeyPaths = [ ];
  sops.gnupg.sshKeyPaths = [ ];
  sops.useSystemdActivation = true;
  sops.secrets = builtins.mapAttrs (_: path: {
    sopsFile = ../../secrets/services.yaml;
    owner = "mirsella";
    path = "${config.users.users.mirsella.home}/.config/${path}";
  }) (import ../../modules/user-secrets.nix)
  // (builtins.mapAttrs (_: secret: secret // { owner = "mirsella"; })
    (import ../../modules/agent-mcp-secrets.nix config.users.users.mirsella.home))
  // {
    healthchecks-nixos-upgrade = {
      sopsFile = ../../secrets/predator-upgrade-healthchecks.yaml;
      key = "nixos-upgrade";
    };
  };

  home-manager.users.mirsella.home.file = {
    ".local/share/cargo/config.toml".text = ''
      [build]
      jobs = 4
    '';
    # A file where T3's home would be: a saved T3 SSH environment cannot create
    # ~/.t3/ssh-launch, so its launch script exits before installing a server.
    # Agents reach Predator over plain SSH instead.
    ".t3".source = ../../pkgs/host-tools/src/sweep/t3-disabled.txt;
  };

  boot = {
    blacklistedKernelModules = [
      # Leave the unused NVIDIA GPU unbound so runtime power management can turn it off.
      "nouveau"
      # Keep the vendor WMI driver unloaded, as on the running server.
      "acer_wmi"
    ];
    # Reboot after a detected CPU lockup or panic instead of waiting for a person.
    kernel.sysctl = {
      "kernel.hardlockup_panic" = 1;
      "kernel.softlockup_panic" = 1;
      "kernel.panic" = 10;
    };
    # Prefer lower CPU power and heat on this always-on server; turbo stays enabled.
    kernel.sysfs.devices.system.cpu.cpufreq = lib.genAttrs
      (map (id: "policy${toString id}") (lib.range 0 7))
      (_: { energy_performance_preference = "balance_power"; });
  };

  services.udev.extraRules = ''
    # Select the TCO watchdog by identity; watchdog0/1 numbering can change at boot.
    SUBSYSTEM=="watchdog", ATTR{identity}=="iTCO_wdt", SYMLINK+="watchdog-itco"

    # Allow the unused NVIDIA graphics function and its upstream port to reach D3cold.
    ACTION=="add", SUBSYSTEM=="pci", KERNEL=="0000:01:00.0", DRIVER=="", ATTR{vendor}=="0x10de", ATTR{device}=="0x1c20", ATTR{power/control}="auto"
  '';
  systemd.settings.Manager = {
    WatchdogDevice = "/dev/watchdog-itco";
    RuntimeWatchdogSec = "60s";
    RebootWatchdogSec = "2min";
  };

  networking = {
    # NetworkManager can adopt the initrd link without applying the LAN profile.
    # Register the router with resolvconf even in that case.
    nameservers = [ "192.168.1.1" ];
    # NetworkManager.conf uses the numeric enum, not nmcli's "magic" alias.
    networkmanager.connectionConfig."ethernet.wake-on-lan" = 64;
    # Keep the deployed keyfile name and UUID so a live switch cannot leave
    # two NetworkManager profiles for the same NIC. Caddy binds to this IP.
    networkmanager.ensureProfiles.profiles.predator-pm-study-lan = {
      connection = {
        id = "predator-pm-study-lan";
        uuid = "c4e6863b-7f76-4a4d-9a48-9937af0b5a36";
        type = "ethernet";
        interface-name = "enp3s0f1";
        autoconnect = true;
        autoconnect-priority = 100;
      };
      ethernet = {
        mac-address = "98:29:a6:3a:a7:50";
        wake-on-lan = 64;
      };
      ipv4 = {
        method = "manual";
        address1 = "192.168.1.19/24,192.168.1.1";
      };
      ipv6.method = "auto";
    };
    firewall.allowedTCPPorts = [ 80 443 4096 14096 ];
  };

  # Keep hibernation disabled independently of the idle and key handlers.
  systemd.sleep.settings.Sleep.AllowHibernation = false;
  services.logind.settings.Login = {
    IdleAction = "ignore";
    HandleSuspendKey = "ignore";
    HandleHibernateKey = "ignore";
  };

  nix.settings = {
    # The CachyOS kernel and ZFS packages must be present here before the next rebuild.
    # Rebuilt after the 2026-10 server compromise with a new key; never trust the old one.
    extra-substituters = [ "https://cache.lantian.pub/lantian" ];
    extra-trusted-public-keys = [ "lantian:WVGO7vsRMSEN+h7Lp7kv6SAmrkEXgUGbbXm7jMDjBuQ=" ];
    # 7.6GB RAM: an uncapped rioterm build once OOM-wedged the box.
    max-jobs = 1;
    cores = 4;
    trusted-public-keys = [
      "main-copy:ffHmA9AO/DRnU3OsF4z0ZuMGJN5hkTsun7zvGP9Tn0g="
    ];
  };

  # The authenticated boot module prunes the system profile before store GC.
  nix.gc.options = lib.mkForce "";

  systemd.services.podman-retire-images = {
    description = "Retire unused digest pins superseded by deployed containers";
    path = [ config.virtualisation.podman.package ];
    unitConfig.OnFailure = [ "failure-alert@%n.service" ];
    serviceConfig = {
      Type = "oneshot";
      ExecStart = lib.escapeShellArgs (
        [ (lib.getExe pkgs.host-tools) "retire-images" "--apply" ]
        ++ map (container: container.image) (builtins.attrValues config.virtualisation.oci-containers.containers)
      );
    };
  };
  systemd.timers.podman-retire-images = {
    wantedBy = [ "timers.target" ];
    timerConfig = {
      OnCalendar = "Sat 10:00";
      Persistent = true;
    };
  };

  # The shared 1G cap held only about eight days here, so the boot log of a
  # server that stays up for weeks was gone.
  services.journald.settings.Journal.SystemMaxUse = lib.mkForce "4G";

  # Leave room for resident services; build large closures on another host.
  # Bound swap as well so memory-heavy builds cannot spend hours thrashing.
  systemd.services.nix-daemon.serviceConfig = {
    MemoryMax = "3G";
    MemorySwapMax = "1G";
  };

  # Swap remains inside the encrypted root filesystem.
  swapDevices = [ { device = "/swapfile"; size = 8 * 1024; } ];

  # Update from the deployed source snapshot, not a working checkout.
  system.autoUpgrade = {
    enable = true;
    flake = "path:${inputs.self.outPath}#${config.networking.hostName}";
    operation = "switch";
    upgrade = false;
    # The build may start from 01:00 to 06:00; activation waits for 04:00 to 08:00.
    dates = "01:00";
    randomizedDelaySec = "0";
    persistent = false;
    allowReboot = false;
  };
  systemd.services.nixos-upgrade = {
    path = [ config.systemd.package pkgs.iproute2 pkgs.util-linux config.boot.zfs.package pkgs.podman ];
    script = lib.mkForce ''
      exec ${lib.getExe pkgs.host-tools} predator-upgrade ${lib.escapeShellArg config.system.autoUpgrade.flake} mirsella
    '';
    unitConfig = {
      ConditionPathExists = config.sops.secrets.healthchecks-nixos-upgrade.path;
      # A skipped ExecCondition is not a failure, so only real failures email.
      OnFailure = [ "failure-alert@%n.service" ];
    };
    serviceConfig = {
      ExecCondition = "${lib.getExe pkgs.host-tools} predator-upgrade-ready mirsella";
      # A skipped ExecCondition must not ping Healthchecks as a success.
      ExecStartPost = "${config.systemd.package}/bin/systemctl --no-block start healthchecks-ping@nixos-upgrade.service";
    };
  };
  services.fstrim = {
    enable = true;
    interval = "Sun 11:00";
  };

  # Order secret installation first without stopping user sessions on rotation.
  systemd.services."user@" = {
    overrideStrategy = "asDropin";
    restartIfChanged = false;
    wants = [ "sops-install-secrets.service" ];
    after = [ "sops-install-secrets.service" ];
  };

  system.stateVersion = "26.05";
}
