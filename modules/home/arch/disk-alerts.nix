{ pkgs, ... }:
{
  systemd.user.services.disk-alerts = {
    Unit.Description = "Warn about low disk and Btrfs allocation space";
    Service = {
      Type = "oneshot";
      ExecStart = "${pkgs.host-tools}/bin/host-tools disk-alerts /";
      StateDirectory = "disk-alerts";
      Environment = [
        "PATH=/usr/bin:/bin"
        "DBUS_SESSION_BUS_ADDRESS=unix:path=%t/bus"
      ];
    };
  };

  systemd.user.timers.disk-alerts = {
    Unit.Description = "Check disk and Btrfs allocation space";
    Timer = {
      OnBootSec = "2min";
      OnUnitInactiveSec = "5min";
      AccuracySec = "30s";
    };
    Install.WantedBy = [ "timers.target" ];
  };
}
