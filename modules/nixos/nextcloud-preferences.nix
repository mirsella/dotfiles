{ config, lib, pkgs, utils, ... }:
let
  mounts = [
    { name = "Fast"; path = "/srv/data/fast"; users = [ "mirsella" "admin" ]; }
    { name = "Tank"; path = "/srv/data/archive"; users = [ "mirsella" "admin" ]; }
    { name = "TankBackup"; path = "/srv/backup"; users = [ "admin" ]; }
  ];
  mountUnits = map (mount: "${utils.escapeSystemdPath mount.path}.mount") mounts;
  sharing = pkgs.writers.writeJSON "nextcloud-sharing.json" { apps.core = {
    shareapi_enabled = "yes";
    shareapi_allow_links = "yes";
    shareapi_allow_public_upload = "yes";
    shareapi_default_permissions = "1";
    shareapi_expire_after_n_days = null;
  }; };
  preferences = pkgs.writers.writeJSON "nextcloud-preferences.json" {
    inherit sharing mounts;
  };
in
{
  services.nextcloud.settings.quota_include_external_storage = true;
  systemd.services.nextcloud-setup = {
    # Give external storage a chance to mount before serving requests.
    # Nextcloud's own data mount is required separately.
    wants = mountUnits;
    after = mountUnits;
    path = [ config.services.nextcloud.occ ];
    serviceConfig.ExecStartPost = lib.mkAfter [
      "${pkgs.host-tools}/bin/host-tools nextcloud-setup ${preferences}"
    ];
  };
}
