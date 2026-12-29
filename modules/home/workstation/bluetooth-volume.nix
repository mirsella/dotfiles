{ lib, pkgs, ... }:
{
  systemd.user.services.bluetooth-volume = {
    Unit.Description = "Restore audio and volume control on LU ACTON 2";
    Service = {
      Type = "simple";
      ExecStart = "${lib.getExe pkgs.host-tools} bluetooth-volume";
      Restart = "on-failure";
      RestartSec = "30s";
    };
    Install.WantedBy = [ "default.target" ];
  };
}
