{ lib, pkgs, ... }:
{
  systemd.user.services.hardware-alerts = {
    Unit = {
      Description = "Show persistent desktop alerts for kernel hardware warnings";
      # A broken follower must surface as a failed unit, not restart forever.
      StartLimitIntervalSec = 300;
      StartLimitBurst = 5;
      # Notifications are exported by plasmashell once the session is up.
      After = [ "plasma-plasmashell.service" ];
    };
    Service = {
      Type = "simple";
      ExecStart = "${lib.getExe pkgs.host-tools} hardware-alerts";
      # Optional: mirrors alerts to Telegram when the env file with the bot
      # credentials exists; local desktop alerts work without it.
      EnvironmentFile = "-%h/.config/telegram.env";
      Environment = [
        "PATH=/usr/bin:/bin"
        "DBUS_SESSION_BUS_ADDRESS=unix:path=%t/bus"
      ];
      Restart = "always";
      RestartSec = 5;
      StateDirectory = "hardware-alerts";
      StateDirectoryMode = "0700";
    };
    Install.WantedBy = [ "default.target" ];
  };
}
