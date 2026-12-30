{ config, lib, ... }:
{
  # Let the kernel compact mostly empty data block groups as soon as
  # unallocated space falls below ten data chunks, harder as it nears zero,
  # instead of waiting for a scheduled balance. The knobs exist only per
  # mount in sysfs, so tmpfiles sets them for every mounted Btrfs at boot.
  # Periodic mode stays off: it waits until more has been freed than written
  # since boot, so a growing filesystem never compacts. Turn it on once the
  # kernel has 9caa079fe66b ("btrfs: arm periodic reclaim on bytes freed").
  xdg.dataFile."btrfs-reclaim/tmpfiles.conf".text = ''
    w /sys/fs/btrfs/*/allocation/data/dynamic_reclaim - - - - 1
    w /sys/fs/btrfs/*/allocation/data/periodic_reclaim - - - - 0
  '';

  home.activation.btrfsReclaim = lib.hm.dag.entryAfter [ "writeBoundary" ] ''
    run /usr/bin/sudo -n /usr/bin/install -Dm644 \
      ${config.xdg.dataFile."btrfs-reclaim/tmpfiles.conf".source} \
      /etc/tmpfiles.d/btrfs-reclaim.conf
    run /usr/bin/sudo -n /usr/bin/systemd-tmpfiles --create /etc/tmpfiles.d/btrfs-reclaim.conf
  '';
}
