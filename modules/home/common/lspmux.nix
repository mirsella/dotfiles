{ pkgs, ... }:
{
  systemd.user.services.lspmux = {
    Unit = {
      Description = "Language server multiplexer server";
      # A restart kills every language server the clients are attached to.
      X-SwitchMethod = "keep-old";
    };
    Service = {
      Type = "simple";
      ExecStart = "${pkgs.lspmux}/bin/lspmux server";
      Restart = "on-failure";
      RestartSec = "5s";
    };
    Install.WantedBy = [ "default.target" ];
  };
}
