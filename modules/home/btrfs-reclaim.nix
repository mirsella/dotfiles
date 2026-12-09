{ config, isNixOS, lib, ... }:
{
  config = lib.mkIf (!isNixOS) {
    # Let the kernel compact mostly empty data block groups as soon as
    # unallocated space falls below ten data chunks, harder as it nears zero,
    # instead of waiting for a scheduled balance. The knobs exist only per
    # mount in sysfs, so tmpfiles sets them for every mounted Btrfs at boot.
    xdg.dataFile."btrfs-reclaim/tmpfiles.conf".text = ''
      w /sys/fs/btrfs/*/allocation/data/dynamic_reclaim - - - - 1
      w /sys/fs/btrfs/*/allocation/data/periodic_reclaim - - - - 1
    '';

    home.activation.btrfsReclaim = lib.hm.dag.entryAfter [ "writeBoundary" ] ''
      run /usr/bin/sudo -n /usr/bin/install -Dm644 \
        ${config.xdg.dataFile."btrfs-reclaim/tmpfiles.conf".source} \
        /etc/tmpfiles.d/btrfs-reclaim.conf
      run /usr/bin/sudo -n /usr/bin/systemd-tmpfiles --create /etc/tmpfiles.d/btrfs-reclaim.conf
    '';
  };
}
