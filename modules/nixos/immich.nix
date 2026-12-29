{ config, pkgs, ... }:
let
  version = "v4.0.1";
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
      # Upgrades the Postgres 14 cluster to 19 on its first start and keeps the
      # old one in /var/lib/immich-pg/14.bak. Once Predator runs 19, switch to
      # the same tag without -upgrade:
      # 19-vectorchord1.5.0@sha256:a1c18549fff597b92a7b7dbe25aac3f0a284195b2ca49d89a5fb15a1a226e0c3
      image = "ghcr.io/immich-app/postgres:19-vectorchord1.5.0-upgrade@sha256:2f889bba4bae8f4dea738d6211339cd062a9ff59793d8eeafc820e2874c4d5ed";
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
      image = "docker.io/valkey/valkey:9@sha256:3add1a336a920ea54770a001ab6feb3da5fceea96a40373a3a2cd469b815f0b7";
      networks = [ "podman" ];
      podman.sdnotify = "healthy";
      extraOptions = healthcheckOptions "redis-cli ping | grep -q PONG";
    };
    immich_server = {
      image = "ghcr.io/immich-app/immich-server:${version}@sha256:f77527b0defb6cb2a031913d654664096258383d80888cae77c15661b9593907";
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
      image = "ghcr.io/immich-app/immich-machine-learning:${version}@sha256:0d8d2f2fcb6da353f4b1ed033300f96748b4a22153bea0d7c47f95053637ccc5";
      volumes = [ "${modelCache}:/cache:nosuid,nodev" ];
      networks = [ "podman" ];
      podman.sdnotify = "healthy";
      extraOptions = healthcheckOptions "python3 healthcheck.py";
    };
  };
}
