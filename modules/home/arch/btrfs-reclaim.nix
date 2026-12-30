{ config, lib, ... }:
{
  # Let the kernel compact mostly empty data block groups as soon as
  # unallocated space falls below ten data chunks, harder as it nears zero,
  # instead of waiting for a scheduled balance. The knobs exist only per
  # mount in sysfs, so tmpfiles sets them for every mounted Btrfs at boot.
  xdg.dataFile."btrfs-reclaim/tmpfiles.conf".text = ''
    w /sys/fs/btrfs/*/allocation/data/dynamic_reclaim - - - - 1
  '';

  # Periodic mode replaces the check on each deletion. Before Linux 7.5
  # (9caa079fe66b) it waits until more has been freed than written since boot,
  # so a growing filesystem never compacts. Turn it on from 7.5.
  xdg.dataFile."btrfs-reclaim/periodic.service".text = ''
    [Unit]
    Description=Turn on periodic Btrfs data reclaim
    ConditionVersion=kernel >=7.5

    [Service]
    Type=oneshot
    ExecStart=/usr/bin/sh -c 'echo 1 | tee /sys/fs/btrfs/*/allocation/data/periodic_reclaim'

    [Install]
    WantedBy=multi-user.target
  '';

  home.activation.btrfsReclaim = lib.hm.dag.entryAfter [ "writeBoundary" ] ''
    run /usr/bin/sudo -n /usr/bin/install -Dm644 \
      ${config.xdg.dataFile."btrfs-reclaim/tmpfiles.conf".source} \
      /etc/tmpfiles.d/btrfs-reclaim.conf
    run /usr/bin/sudo -n /usr/bin/systemd-tmpfiles --create /etc/tmpfiles.d/btrfs-reclaim.conf
    run /usr/bin/sudo -n /usr/bin/install -Dm644 \
      ${config.xdg.dataFile."btrfs-reclaim/periodic.service".source} \
      /etc/systemd/system/btrfs-periodic-reclaim.service
    run /usr/bin/sudo -n /usr/bin/systemctl daemon-reload
    run /usr/bin/sudo -n /usr/bin/systemctl enable --now btrfs-periodic-reclaim.service
  '';
}
