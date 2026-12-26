{ pkgs, ... }:
{
  systemd.user.services.sleev-maintenance = {
    Unit = {
      Description = "Trim inactive Sleev history and reclaim free SQLite pages";
      After = [ "sleeve-gateway.service" ];
      Requisite = [ "sleeve-gateway.service" ];
      ConditionPathExists = [
        "%h/.local/share/sleev/sleeve.sqlite"
        "%h/.local/share/sleev/trim-20261226/verified"
      ];
    };
    Service = {
      Type = "oneshot";
      Environment = "PATH=${pkgs.iproute2}/bin:${pkgs.idle-watchdog}/bin:%h/.local/bin:/usr/bin";
      UnsetEnvironment = "T3CODE_THREAD_ID T3_THREAD_ID";
      ExecStart = "${pkgs.host-tools}/bin/sleev-maintenance";
      Nice = 15;
      IOSchedulingClass = "idle";
      UMask = "0077";
      TimeoutStartSec = "20min";
    };
  };
  systemd.user.timers.sleev-maintenance = {
    Timer = {
      OnCalendar = "*-*-* *:00/5:00";
      AccuracySec = "15s";
      Persistent = true;
    };
    Install.WantedBy = [ "timers.target" ];
  };
}
