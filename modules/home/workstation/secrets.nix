{ config, lib, ... }:
let
  home = config.home.homeDirectory;
in
{
  sops = {
    # Post-quantum identity shared by the desktops; see docs/local-operations.md#age-identities.
    age.keyFile = "${home}/.config/sops/age/keys.txt";
    age.sshKeyPaths = [ ];
    defaultSopsFile = ../../../secrets/services.yaml;
    secrets =
      builtins.mapAttrs (_: path: { path = "${home}/.config/${path}"; }) (
        import ../../user-secrets.nix
        // {
          telegram_env = "telegram.env";
          anthropic_grant_api_key = "opencode/anthropic-grant-key";
          anthropic_console_session = "opencode/anthropic-console-session";
        }
      )
      // import ../../agent-mcp-secrets.nix home
      // {
        rclone_conf = {
          sopsFile = ../../../secrets/webdav.yaml;
          path = "${home}/.config/rclone/rclone.conf";
          mode = "0600";
        };
      };
  };

  # The daemon loads the key on startup; wait for sops-nix to install it.
  systemd.user.services.atuin-daemon = lib.mkIf config.programs.atuin.daemon.enable {
    Unit.Wants = [ "sops-nix.service" ];
    Unit.After = [ "sops-nix.service" ];
  };
}
