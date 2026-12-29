{ config, inputs, pkgs, ... }:
let
  pins = builtins.fromJSON (builtins.readFile "${inputs.immich-pins}/images.json");
  mediaPath = "/srv/data/fast/Photos";
  modelCache = "/srv/immich-models";
  # Data the server can download again, such as reverse geocoding.
  serverCache = "/var/cache/immich";
  passwordMount = "${config.sops.secrets.immich_db_password.path}:/run/secrets/db_password:ro";
  configFile = (pkgs.formats.json { }).generate "immich.json" {
    server.externalDomain = "https://photos.mirsella.mooo.com";
    machineLearning.urls = [ "http://immich_ml:3003" ];
    backup.database.enabled = false;
  };
  healthcheckOptions = command: [
    "--health-cmd=${command}"
    "--health-interval=30s"
    "--health-start-period=120s"
    "--health-on-failure=kill"
  ];
in
{
  # Carry the effective pins into the next nightly run, even if Git is behind.
  environment.etc."immich-images.json".text = builtins.toJSON pins;
  assertions = [
    {
      assertion =
        builtins.match "v[0-9]+\\.[0-9]+\\.[0-9]+" pins.version != null
        && builtins.all (ref: builtins.match ".*@sha256:[0-9a-f]{64}" ref != null)
          [ pins.postgres pins.valkey ]
        && builtins.all (digest: builtins.match "sha256:[0-9a-f]{64}" digest != null)
          [ pins.server pins.ml ];
      message = "Immich needs a stable version and four immutable image digests";
    }
  ];

  sops.secrets.immich_db_password = {
    sopsFile = ../../secrets/immich.yaml;
    key = "db_password";
    restartUnits = [ "podman-immich_postgres.service" "podman-immich_server.service" ];
  };

  virtualisation.oci-containers.backend = "podman";

  systemd.tmpfiles.rules = [
    "d /var/lib/immich-pg 0700 999 999 -"
    "d ${serverCache} 0700 root root -"
  ];

  systemd.services = {
    podman-immich_postgres = {
      requires = [ "sops-install-secrets.service" ];
      after = [ "sops-install-secrets.service" ];
      serviceConfig.RestartSec = "5s";
    };
    podman-immich_server = {
      requires = [ "sops-install-secrets.service" ];
      after = [ "sops-install-secrets.service" ];
      unitConfig.RequiresMountsFor = [ mediaPath ];
      serviceConfig.RestartSec = "5s";
      path = [ pkgs.util-linux ];
      serviceConfig.ExecStartPre = "${pkgs.host-tools}/bin/host-tools require-mount fast/data /srv/data/fast ${mediaPath}";
    };
    podman-immich_redis.serviceConfig.RestartSec = "5s";
    podman-immich_ml = {
      unitConfig.RequiresMountsFor = [ modelCache ];
      serviceConfig = {
        RestartSec = "5s";
        ExecStartPre = "${pkgs.util-linux}/bin/findmnt --source fast/models --mountpoint ${modelCache}";
      };
    };
  };

  virtualisation.oci-containers.containers = {
    immich_postgres = {
      # /var/lib/immich-pg/14.bak is the Postgres 14 cluster from before the
      # upgrade; delete it once 19 has proven itself.
      image = pins.postgres;
      environment = {
        POSTGRES_USER = "immich";
        POSTGRES_DB = "immich";
        POSTGRES_PASSWORD_FILE = "/run/secrets/db_password";
        POSTGRES_INITDB_ARGS = "--data-checksums";
        TZ = config.time.timeZone;
      };
      volumes = [ "/var/lib/immich-pg:/var/lib/postgresql/data" passwordMount ];
      networks = [ "podman" ];
      podman.sdnotify = "healthy";
      extraOptions = healthcheckOptions "pg_isready -h 127.0.0.1 -U immich -d immich"
        ++ [ "--shm-size=128m" ];
    };
    immich_redis = {
      image = pins.valkey;
      networks = [ "podman" ];
      podman.sdnotify = "healthy";
      extraOptions = healthcheckOptions "redis-cli ping | grep -q PONG";
    };
    immich_server = {
      image = "ghcr.io/immich-app/immich-server:${pins.version}@${pins.server}";
      dependsOn = [ "immich_postgres" "immich_redis" ];
      ports = [ "127.0.0.1:2283:2283" ];
      environment = {
        IMMICH_CONFIG_FILE = "/etc/immich.json";
        DB_HOSTNAME = "immich_postgres";
        DB_USERNAME = "immich";
        DB_DATABASE_NAME = "immich";
        DB_PASSWORD_FILE = "/run/secrets/db_password";
        REDIS_HOSTNAME = "immich_redis";
        TZ = config.time.timeZone;
      };
      volumes = [
        "${mediaPath}:/data"
        "${serverCache}:/cache"
        "${configFile}:/etc/immich.json:ro"
        passwordMount
      ];
      networks = [ "podman" ];
      podman.sdnotify = "healthy";
      extraOptions = healthcheckOptions "immich-healthcheck";
    };
    immich_ml = {
      image = "ghcr.io/immich-app/immich-machine-learning:${pins.version}@${pins.ml}";
      volumes = [ "${modelCache}:/cache:nosuid,nodev" ];
      networks = [ "podman" ];
      podman.sdnotify = "healthy";
      extraOptions = healthcheckOptions "python3 healthcheck.py";
    };
  };
}
