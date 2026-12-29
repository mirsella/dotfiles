{ config, lib, pkgs, ... }:
{
  imports = [ ./nextcloud-preferences.nix ];

  # Cloudflare Email Sending token on the Voxride account, shared by every
  # Predator mail sender. Nextcloud owns it because PHP reads it directly.
  sops.secrets.cloudflare-email = {
    sopsFile = ../../secrets/email.yaml;
    key = "cloudflare_email_token";
    owner = "nextcloud";
    restartUnits = [
      "nextcloud-setup.service"
      "phpfpm-nextcloud.service"
    ];
  };

  services.nextcloud = {
    enable = true;
    package = pkgs.nextcloud35;
    hostName = "mirsella.mooo.com";
    https = true;
    database.createLocally = true;
    configureRedis = true;
    maxUploadSize = "16G";
    # rclone sends Nextcloud chunks as application/x-www-form-urlencoded, and
    # Nextcloud 35 reads such PUT bodies into PHP memory before storing them.
    # Keep the rclone remote's nextcloud_chunk_size (secrets/webdav.yaml) at
    # 100M: 1G chunks exhaust this limit and fail with HTTP 500.
    phpOptions.memory_limit = lib.mkForce "512M";
    cli.memoryLimit = "1G";
    poolSettings = {
      "pm" = "dynamic";
      "pm.max_children" = 4;
      "pm.start_servers" = 1;
      "pm.min_spare_servers" = 1;
      "pm.max_spare_servers" = 2;
      "pm.max_requests" = 500;
    };
    config.dbtype = "pgsql";
    settings = {
      # UTC, so expensive jobs run after the 07:00 local wake-up year-round.
      maintenance_window_start = 6;
      default_phone_region = "FR";
      trusted_proxies = [ "127.0.0.1" ];
      trusted_domains = [ "mirsella.mooo.com" ];
      overwritehost = "mirsella.mooo.com";
      overwriteprotocol = "https";
      overwritewebroot = "/nextcloud";
      "overwrite.cli.url" = "https://mirsella.mooo.com/nextcloud";
      mail_smtpmode = "smtp";
      mail_smtphost = "smtp.mx.cloudflare.net";
      mail_smtpport = 465;
      mail_smtpsecure = "ssl";
      mail_smtpauth = true;
      mail_smtpname = "api_token";
      mail_from_address = "noreply";
      mail_domain = "voxride.com";
      enabledPreviewProviders = [
        "OC\\Preview\\BMP"
        "OC\\Preview\\GIF"
        "OC\\Preview\\JPEG"
        "OC\\Preview\\PNG"
        "OC\\Preview\\XBM"
        "OC\\Preview\\MP3"
        "OC\\Preview\\TXT"
        "OC\\Preview\\MarkDown"
        "OC\\Preview\\Movie"
      ];
    };
    extraApps = {
      integration_immich = pkgs.fetchNextcloudApp {
        appName = "integration_immich";
        appVersion = "1.13.2";
        sha256 = "ZYKub119HcuCYJ4rHtoarsY2HqSIovAggPVLbBecAfM=";
        url = "https://github.com/xXRoxXeRXx/integration_immich/releases/download/v1.13.2/integration_immich.tar.gz";
        license = "agpl3Plus";
      };
      checksum = pkgs.fetchNextcloudApp {
        appName = "checksum";
        appVersion = "2.1.2";
        sha256 = "6qPZvsml3LBYuuDnMwHg4WssxyQjr6op3AKlsMBLCGk=";
        url = "https://github.com/westberliner/checksum/releases/download/v2.1.2/checksum.tar.gz";
        license = "agpl3Plus";
      };
    };
    secrets.mail_smtppassword = config.sops.secrets.cloudflare-email.path;
    # Tells sync clients about changes so they don't have to poll.
    notify_push = {
      enable = true;
      nextcloudUrl = "https://mirsella.mooo.com/nextcloud";
    };
  };

  # Clients use the public URL above, but the daemon must skip Caddy: Caddy
  # replaces X-Forwarded-For, which fails notify_push's trusted proxy check.
  systemd.services.nextcloud-notify_push.environment.NEXTCLOUD_URL = lib.mkForce "http://127.0.0.1:8080";

  systemd.services.nextcloud-setup = {
    requires = [ "sops-install-secrets.service" ];
    after = [ "sops-install-secrets.service" ];
    unitConfig.RequiresMountsFor = [ "/var/lib/nextcloud/data" ];
  };
  systemd.services.phpfpm-nextcloud.unitConfig.RequiresMountsFor = [ "/var/lib/nextcloud/data" ];
  systemd.services.nextcloud-cron.unitConfig.RequiresMountsFor = [ "/var/lib/nextcloud/data" ];

  services.nginx.virtualHosts."mirsella.mooo.com".listen = [
    {
      addr = "127.0.0.1";
      port = 8080;
    }
  ];
}
