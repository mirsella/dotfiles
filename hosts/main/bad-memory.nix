{ config, lib, ... }:
{
  # Known bad physical pages, reserved with `memmap=` in the boot entries until
  # November 2026. The kernel moves any data off them and doesn't use them again
  # until the next boot. Unlike `memmap=`, this covers every boot entry.
  xdg.dataFile."bad-memory/tmpfiles.conf".text =
    lib.concatMapStrings
      (page: "w+ /sys/devices/system/memory/soft_offline_page - - - - ${page}\n")
      [
        "0x1BB98000"
        "0x7707FB000"
        "0x7707FD000"
      ];

  home.activation.badMemory = lib.hm.dag.entryAfter [ "writeBoundary" ] ''
    run /usr/bin/sudo -n /usr/bin/install -Dm644 \
      ${config.xdg.dataFile."bad-memory/tmpfiles.conf".source} \
      /etc/tmpfiles.d/bad-memory.conf
    run /usr/bin/sudo -n /usr/bin/systemd-tmpfiles --create /etc/tmpfiles.d/bad-memory.conf
  '';
}
