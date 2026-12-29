{ lib, pkgs, ... }:
{
  # The Marshall Acton II ("LU ACTON 2") often reconnects with its audio link
  # but no AVRCP, so it stays at its own level and ignores the desktop's volume.
  systemd.user.services.bluetooth-volume = {
    Unit.Description = "Restore the Bluetooth speaker's volume link";
    Service = {
      Type = "simple";
      ExecStart = "${lib.getExe pkgs.host-tools} bluetooth-volume";
      Restart = "on-failure";
      RestartSec = "30s";
    };
    Install.WantedBy = [ "default.target" ];
  };
}
