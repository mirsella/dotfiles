{ config, lib, pkgs, ... }:
let
  physical = import ../../hosts/predator/disks.nix;
  mountpoint = "/srv/backup/recovery";
  dataset = config.fileSystems.${mountpoint}.device;
  # Restart only the daemons that were running, so one stopped on purpose
  # (for example while pairing again) stays stopped after the backup.
  messagingActive = "/run/messaging-backup.active";
  messagingStop = pkgs.writeShellScript "messaging-backup-stop" ''
    for unit in whatsapp-mcp.service openmessage.service telegram-mcp.service; do
      ${pkgs.systemd}/bin/systemctl is-active --quiet "$unit" && echo "$unit"
    done > ${messagingActive}
    xargs --no-run-if-empty ${pkgs.systemd}/bin/systemctl stop < ${messagingActive}
  '';
  messagingStart = pkgs.writeShellScript "messaging-backup-start" ''
    [ -f ${messagingActive} ] || exit 0
    xargs --no-run-if-empty ${pkgs.systemd}/bin/systemctl start < ${messagingActive}
    rm ${messagingActive}
  '';
  jobs = {
    db-backup = {
      description = "Back up Nextcloud and Immich databases and Nextcloud configuration";
      startAt = "23:00";
      out = "${mountpoint}/db";
      requires = [ "postgresql.service" "podman-immich_postgres.service" ];
      directories = [ ];
      commands = [
        {
          program = "${pkgs.util-linux}/bin/runuser";
          args = [ "-u" "postgres" "--" "${config.services.postgresql.package}/bin/pg_dump" "--format=custom" "nextcloud" ];
          stdout = "nextcloud.dump";
        }
        {
          program = "${pkgs.podman}/bin/podman";
          args = [ "exec" "immich_postgres" "pg_dump" "--format=custom" "-U" "immich" "immich" ];
          stdout = "immich.dump";
        }
        {
          program = "${pkgs.gnutar}/bin/tar";
          args = [ "--create" "--dereference" "--file=nextcloud-config.tar" "--directory=${config.services.nextcloud.home}" "config" ];
        }
      ];
    };
    ente-db-backup = {
      description = "Back up Ente's database and Museum configuration";
      startAt = "23:05";
      out = "${mountpoint}/ente";
      wants = [ "podman-ente_postgres.service" ];
      notification.OnFailure = [ "ente-db-backup-alert.service" ];
      directories = [ ];
      commands = [
        {
          program = "${pkgs.podman}/bin/podman";
          args = [ "exec" "ente_postgres" "pg_dump" "--format=custom" "-U" "ente" "ente" ];
          stdout = "ente.dump";
        }
        {
          program = "${pkgs.gnutar}/bin/tar";
          args = [
            "--create" "--file=ente-config.tar" "--directory=/run/ente_api" "museum.yaml"
          ];
        }
      ];
    };
    # Linked-device sessions; restoring them avoids pairing each app again.
    # Stop the daemons so their SQLite stores are copied at rest.
    messaging-backup = {
      description = "Back up WhatsApp, Google Messages and Telegram MCP sessions";
      startAt = "23:15";
      out = "${mountpoint}/messaging";
      directories = [ ];
      serviceConfig = {
        ExecStartPre = messagingStop;
        ExecStopPost = messagingStart;
      };
      commands = [
        {
          program = "${pkgs.gnutar}/bin/tar";
          args = [ "--create" "--file=messaging.tar" "--directory=/var/lib" "whatsapp-mcp" "openmessage" "telegram-mcp" ];
        }
      ];
    };
    recovery-backup = {
      description = "Back up LUKS headers, TPM policy authorities, SOPS identity and Secure Boot keys";
      startAt = "Sun 23:10";
      out = mountpoint;
      requires = [ ];
      directories = [ "luks" ];
      commands = lib.concatLists (lib.mapAttrsToList (name: device: [
        {
          program = "${pkgs.cryptsetup}/bin/cryptsetup";
          args = [ "luksHeaderBackup" device "--header-backup-file" "luks/${name}.header" ];
        }
        {
          program = "${pkgs.cryptsetup}/bin/cryptsetup";
          args = [ "luksUUID" "luks/${name}.header" ];
          stdout = "luks/${name}.uuid";
        }
      ]) physical.luks) ++ [
        {
          program = "${pkgs.gnutar}/bin/tar";
          args = [ "--create" "--dereference" "--file=system-secrets.tar" "--directory=/" ]
            ++ map (lib.removePrefix "/") ([ "/var/lib/sbctl" "/var/lib/predator-boot" ] ++ config.sops.age.sshKeyPaths);
        }
      ];
    };
  };
in
{
  systemd.services = lib.mapAttrs (name: job: {
    inherit (job) description startAt;
    requires = job.requires or [ ];
    wants = job.wants or [ ];
    after = (job.requires or [ ]) ++ (job.wants or [ ]);
    unitConfig = {
      RequiresMountsFor = [ mountpoint ];
    } // (job.notification or {
      OnSuccess = [ "healthchecks-ping@${name}.service" ];
    });
    path = [ pkgs.util-linux ];
    serviceConfig = {
      Type = "oneshot";
      UMask = "0077";
      ExecStart = "${pkgs.host-tools}/bin/host-tools backup ${pkgs.writers.writeJSON "${name}.json" {
        inherit dataset mountpoint;
        output = job.out;
        inherit (job) commands directories;
      }}";
    } // job.serviceConfig or { };
  }) jobs // {
    sanoid.after = [ "ente-db-backup.service" ];
    ente-db-backup-alert = {
      description = "Email Ente database backup failures";
      wants = [ "network-online.target" ];
      after = [ "network-online.target" "sops-install-secrets.service" ];
      serviceConfig = {
        Type = "oneshot";
        StandardInput = "text";
        StandardInputText = "The Ente database backup failed on Predator. See journalctl -u ente-db-backup.service.";
        ExecStart = ''${pkgs.host-tools}/bin/host-tools storage-mail ${config.sops.secrets.cloudflare-email.path} mirsella@protonmail.com "Predator: Ente database backup failed"'';
      };
    };
  };
  systemd.timers = lib.mapAttrs (_: _: { timerConfig.Persistent = true; }) jobs;
}
