{
  lib,
  config,
  pkgs,
  utils,
  ...
}:
let
  physical = import ../../hosts/predator/disks.nix;
  pools = (import ../../disko.nix).disko.devices.zpool;
  # Include Sweep's index and archives together. Caches and builds are disposable.
  fastDatasets = builtins.attrNames (removeAttrs pools.fast.datasets [ "builds" "models" "packages" ]);
  fastDatasetNames = map (name: "fast/${name}") fastDatasets;
  fastMountpoints = map (name: pools.fast.datasets.${name}.mountpoint) fastDatasets;
  buildDir = pools.fast.datasets.builds.mountpoint;
  packages = pools.fast.datasets.packages.mountpoint;
  sweep = pools.fast.datasets.sweep.mountpoint;
  userCaches = {
    ".cache/nix" = "${packages}/nix";
    ".cache/pnpm" = "${packages}/pnpm";
    ".local/share/pnpm/package-manager-store" = "${packages}/package-manager-store";
    ".local/share/pnpm/store" = "${packages}/store";
    ".npm" = "${packages}/npm";
  };
  checkMount = name: "${pkgs.util-linux}/bin/findmnt --source fast/${name} --mountpoint ${pools.fast.datasets.${name}.mountpoint}";
  buildGuard = {
    unitConfig.RequiresMountsFor = [ buildDir ];
    serviceConfig.ExecStartPre = [ (checkMount "builds") ];
  };
  privateDirs = name: commands: {
    wantedBy = [ "multi-user.target" ];
    unitConfig.RequiresMountsFor = [ pools.fast.datasets.${name}.mountpoint ];
    serviceConfig = {
      Type = "oneshot";
      RemainAfterExit = true;
      ExecStartPre = checkMount name;
      ExecStart = map (args: "${pkgs.coreutils}/bin/install -d -m0700 ${args}") commands;
    };
  };
  repack = user: cache: {
    description = "Compact ${user}'s Nix download cache";
    startAt = "Sat 14:30";
    requires = [ "fast-packages.service" ];
    after = [ "fast-packages.service" "nixos-upgrade.service" ];
    unitConfig = {
      RequiresMountsFor = [ packages ];
      ConditionPathIsDirectory = "${cache}/objects/pack";
      OnFailure = [ "failure-alert@%n.service" ];
    };
    serviceConfig = {
      Type = "oneshot";
      User = user;
      Nice = 19;
      IOSchedulingClass = "idle";
      ExecStartPre = checkMount "packages";
      ExecStart = "${pkgs.git}/bin/git -C ${cache} -c pack.threads=1 repack -d --geometric=3";
    };
  };
  resticBackup = config.services.restic.backups.fast;
  zfs = "${config.boot.zfs.package}/bin/zfs";
  zpool = "${config.boot.zfs.package}/bin/zpool";
  unlockUnit = name: "systemd-cryptsetup@${utils.escapeSystemdPath "${name}-crypt"}.service";
  tankUnlocks = map unlockUnit (builtins.attrNames physical.hdds);
  backupUnlocks = map unlockUnit (builtins.attrNames physical.backupHdds);
  poolLifecycle = pool: {
    # Reverse the import ordering at shutdown: unmount, export, then detach LUKS.
    # A live configuration switch must not export pools beneath running writers.
    restartIfChanged = false;
    stopIfChanged = false;
    serviceConfig.ExecStop = "${zpool} export ${lib.escapeShellArg pool}";
  };
in
{
  sops.secrets."restic-password" = {
    sopsFile = ../../secrets/restic.yaml;
  };

  boot.zfs.extraPools = builtins.attrNames pools;
  # ZFS lives inside LUKS, not on the raw disks enumerated by by-id. Discover
  # decrypted devices by their stable crypttab mapper names after unlock.
  boot.zfs.pools = lib.genAttrs (builtins.attrNames pools) (_: {
    devNodes = "/dev/mapper";
  });

  # Every dataset has a legacy mount unit. The generic ZFS mount service
  # would make local-fs.target (and SSH) wait for every pool import.
  systemd.services.zfs-mount.enable = false;

  systemd.services.zfs-import-fast = poolLifecycle "fast" // {
    after = [ (unlockUnit "fast") ];
    requires = [ (unlockUnit "fast") ];
  };

  systemd.services.zfs-import-tank = poolLifecycle "tank" // {
    after = tankUnlocks;
    wants = tankUnlocks;
  };
  systemd.services.zfs-import-backups = poolLifecycle "backups" // {
    after = backupUnlocks;
    wants = backupUnlocks;
  };

  fileSystems = builtins.listToAttrs (lib.concatLists (lib.mapAttrsToList (pool: spec:
    lib.mapAttrsToList (name: dataset: lib.nameValuePair dataset.mountpoint {
      device = "${pool}/${name}";
      fsType = "zfs";
      options = dataset.mountOptions;
    }) (lib.filterAttrs (_: dataset: dataset ? mountpoint) spec.datasets)
  ) pools));

  # Root's unattended upgrade opens the local store directly. The daemon
  # handles unprivileged builds. Neither may build on the bare mountpoint.
  nix.settings.build-dir = buildDir;
  systemd.services.nix-daemon = buildGuard;
  systemd.services.nixos-upgrade = lib.mkMerge [
    buildGuard
    {
      requires = [ "fast-packages.service" ];
      after = [ "fast-packages.service" ];
      unitConfig.RequiresMountsFor = [ packages ];
      serviceConfig.ExecStartPre = [ (checkMount "packages") ];
      environment.XDG_CACHE_HOME = "${packages}/upgrade";
    }
  ];

  # Leave the bare mountpoints root-owned and empty. All writable paths
  # live below them so an unavailable SSD cannot redirect writes to root.
  systemd.services.fast-packages = privateDirs "packages" [
    "-o mirsella -g users ${lib.concatStringsSep " " (builtins.attrValues userCaches)}"
    "-o root -g root ${packages}/upgrade"
  ];
  systemd.services.fast-sweep = privateDirs "sweep" [
    "-o mirsella -g users ${sweep}/data ${sweep}/state"
  ];

  home-manager.users.mirsella = { config, ... }: {
    home.file = lib.mapAttrs (_: target: {
      source = config.lib.file.mkOutOfStoreSymlink target;
    }) (userCaches // {
      ".local/share/sweep" = "${sweep}/data";
      ".local/state/sweep" = "${sweep}/state";
    });
    systemd.user.services.sweep.Service = {
      # The service and interactive Sweep share the same linked state directory.
      StateDirectory = lib.mkForce "";
      ExecStartPre = [ (checkMount "sweep") (checkMount "packages") ];
    };
  };

  # Tarball caches are Git object stores without refs. Geometric repacking
  # removes superseded packs but preserves objects needed by Nix's fetcher.
  systemd.services.nix-repack-upgrade = repack "root" "${packages}/upgrade/nix/tarball-cache-v2";
  systemd.services.nix-repack-user = repack "mirsella" "${packages}/nix/tarball-cache-v2";

  systemd.services.root-reserve = {
    description = "Keep 2% of the encrypted ext4 root for privileged writes";
    wantedBy = [ "multi-user.target" ];
    serviceConfig = {
      Type = "oneshot";
      RemainAfterExit = true;
      ExecStartPre = "${pkgs.util-linux}/bin/findmnt --types ext4 --source /dev/mapper/crypt-root --mountpoint /";
      ExecStart = "${pkgs.e2fsprogs}/bin/tune2fs -m 2 /dev/mapper/crypt-root";
    };
  };

  services.zfs = {
    autoScrub = {
      enable = true;
      interval = "*-*-01 10:00";
      randomizedDelaySec = "30min";
      pools = config.boot.zfs.extraPools;
    };
    trim = {
      enable = true;
      interval = "Sun 11:30";
      randomizedDelaySec = "15min";
    };
  };

  # Snapshot unchanged datasets too: ZFS shares their blocks.
  services.sanoid = {
    enable = true;
    interval = "23:30";
    templates.keep = {
      hourly = 0;
      daily = 7;
      weekly = 2;
      monthly = 0;
      yearly = 0;
      autoprune = true;
    };
    datasets = lib.genAttrs (fastDatasetNames ++ [ "tank/archive" "backups/data" ]) (_: {
      autosnap = true;
      use_template = [ "keep" ];
      recursive = true;
    });
  };
  systemd.services.sanoid = {
    after = [
      "zfs-import.target"
      "db-backup.service"
    ];
    unitConfig.OnSuccess = [ "healthchecks-ping@sanoid.service" ];
  };
  systemd.timers.sanoid.timerConfig.Persistent = true;

  # Nightly restic backup of the fast pool to the separate backups pool:
  # retention spans months, restore is file-level, and the backup runs
  # against a throwaway snapshot instead of the live tree.
  services.restic.backups.fast = {
    initialize = true;
    repository = "/srv/backup/restic";
    passwordFile = config.sops.secrets."restic-password".path;
    paths = map (mountpoint: "${mountpoint}/.zfs/snapshot/restic-backup") fastMountpoints;
    # This repository is dedicated to fast. Adding a dataset must not leave
    # the previous set of paths in a separate retention group forever.
    pruneOpts = [
      "--group-by host"
      "--keep-daily 7"
      "--keep-weekly 8"
      "--keep-monthly 6"
    ];
    backupPrepareCommand = lib.concatMapStrings (dataset: ''
      ${zfs} destroy -r ${dataset}@restic-backup 2>/dev/null || true
      ${zfs} snapshot ${dataset}@restic-backup
    '') fastDatasetNames;
    backupCleanupCommand = lib.concatMapStrings (dataset: ''
      ${zfs} destroy -r ${dataset}@restic-backup 2>/dev/null || true
    '') fastDatasetNames;
    timerConfig = {
      OnCalendar = "23:50";
      Persistent = true;
    };
  };
  systemd.services."restic-backups-fast" = {
    requires = [ "zfs-import-fast.service" "zfs-import-backups.service" ];
    after = [ "zfs-import-fast.service" "zfs-import-backups.service" ];
    unitConfig = {
      RequiresMountsFor = [ "/srv/backup" ] ++ fastMountpoints;
      OnSuccess = [ "healthchecks-ping@restic-backup.service" ];
    };
  };

  # The module marks its timer X-OnlyManualStart, so `nixos-rebuild switch`
  # never starts it; enable it like any other timer.
  systemd.timers."restic-backups-fast".unitConfig.X-OnlyManualStart = lib.mkForce false;

  # Monthly sampled read: a successful backup write does not prove the
  # repository is intact.
  systemd.services.restic-check = {
    description = "Verify restic repository integrity (sampled data read)";
    requires = [ "zfs-import-backups.service" ];
    after = [ "zfs-import-backups.service" ];
    unitConfig = {
      RequiresMountsFor = [ "/srv/backup" ];
      OnSuccess = [ "healthchecks-ping@restic-check.service" ];
    };
    serviceConfig = {
      Type = "oneshot";
      ExecStart = "${resticBackup.package}/bin/restic -r ${resticBackup.repository} --password-file ${resticBackup.passwordFile} check --read-data-subset=10%%";
    };
  };
  systemd.timers.restic-check = {
    wantedBy = [ "timers.target" ];
    timerConfig = {
      OnCalendar = "*-*-05 05:00";
      Persistent = true;
    };
  };
}
