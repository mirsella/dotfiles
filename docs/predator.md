# Predator

## Predator storage

`fast` is the separate 240 GB encrypted SSD. Its `fast/builds` dataset holds
temporary Nix builds at `/srv/builds` (48 GiB quota, LZ4, no snapshots or
backups). The Nix daemon and nightly upgrade check the mounted dataset before
starting. If `fast` is unavailable, boot and SSH still work. The Nix store,
swap and signed rollback generations stay on root. The encrypted ext4
root reserves 2% of its blocks for privileged writes.

- `fast/models` at `/srv/immich-models` holds Immich's ML cache (8 GiB).
- `fast/packages` at `/srv/packages` holds npm, pnpm and Nix download
  caches (12 GiB). The upgrade uses a private cache; interactive root
  commands keep their normal paths. On Saturdays at 14:30 Git repacks
  the two Nix tarball caches without pruning unreferenced objects.
- `fast/sweep` at `/srv/sweep` holds Sweep's recovery bundles and index.
  Restore `data` and `state` together. Only this dataset of the three
  needs snapshots and backups.

On an existing pool, check `zfs list -r fast` before switching. If the
dataset is missing, run `sudo zfs create -o mountpoint=legacy -o compression=lz4 -o quota=48G fast/builds`.
After activation, verify `findmnt -M /srv/builds -S fast/builds` and
`zfs get quota,compression fast/builds`. Never rerun disko on installed disks.
Create missing `models`, `packages` and `sweep` datasets the same way
with their respective quotas (none on `sweep`). Before switching, mount
them, pause Sweep, copy its data and state and the package caches with
`rsync -aH`, and check the copies by checksum. Move the originals aside
so Home Manager can link the existing paths. Copy the `immich-model-cache`
volume to the models mount before replacing it. Verify `sweep wip`, the
backup and the healthy ML container's `/cache` bind before retiring originals.

Four HDDs provide two LUKS-encrypted RAIDZ1 pools:

- `tank` uses a roughly 750 GB section of each HDD: the Seagate 1 TB, Toshiba
  750 GB and two WD 1 TB drives. Nominal usable capacity is about 2.25 TB before
  ZFS overhead and reserved space. `tank/archive` mounts at `/srv/data/archive`.
- `tank/scratch` mounts at `/home/mirsella/dev/scratch` without a dataset quota.
  It is excluded from snapshots and backups. Sweep still manages its workspaces.
  When provisioning or restoring the mount, make the empty directory on
  the root filesystem `root:root` with mode `0555` before mounting. After
  `findmnt -n -o SOURCE -M /home/mirsella/dev/scratch` confirms `tank/scratch`,
  set the mounted directory's owner to `mirsella`. This makes builds fail
  rather than fill the root filesystem if `tank` is unavailable.
- `backups` uses the remaining roughly 250 GB sections of the three 1 TB HDDs.
  Nominal usable capacity is about 500 GB. `backups/data` mounts at `/srv/backup`,
  with `backups/data/recovery` mounted separately at `/srv/backup/recovery`.

Both pools remain available after any one physical HDD fails. They share three
HDDs, so the backup pool is independent of the SSD originals, not of the HDD
archive. When replacing a 1 TB HDD, recreate both encrypted partitions and
resilver its member in each pool. The 750 GB HDD belongs only to `tank`.

`hosts/predator/disks.nix` defines the physical drive identities shared by
boot, provisioning, unlocking and monitoring. `disko.nix` defines the data mount
layout consumed by the installed system without importing its formatter.
Native systemd crypttab units open data
disks in parallel by persistent disk ID. Only the OS disk unlocks in initrd;
data devices use bounded, noninteractive, optional unlocking. RAIDZ1 import can
continue when one HDD is missing. Pool discovery searches the decrypted
`/dev/mapper` names after unlocking. Shutdown unmounts datasets, exports pools
without force, then closes LUKS mappings; live configuration switches leave
imported pools running. All data mounts use `legacy` and `nofail`, so
data-disk failures leave the OS and SSH available. Data-dependent services require
their mounts and refuse the bare OS filesystem. Preserve
the policy authorities under `/var/lib/predator-boot` when reinstalling.
`disko.nix` is only for a fresh installation and formats the data SSD and all four HDDs.

SMART checks all six physical disks, runs daily short self-tests at noon and
weekly long tests on Sunday: SSDs and `tank3` at 13:00, `tank1` at 14:00,
`tank2` at 15:00 and `tank4` at 16:00.
Temperature emails start at 55 C for HDDs and 80 C for SSDs.
`smartd` saves its baseline in `/var/lib/smartd`. On the Hynix root SSD it
logs changes to raw attribute 179 and emails on changes to 5, 187, 198 or
199. Compare vendor-specific changes with self-tests and kernel I/O errors.
SMART sends warnings through Cloudflare Email Sending to
`mirsella@protonmail.com`. USB disks can reconnect
without stopping monitoring of the other disks. ZED emails device faults,
I/O errors, checksum errors and scrub failures using the same Cloudflare
Email Sending token as Nextcloud, Ente and Beszel. The kernel-journal watcher
also sends USB connection errors to Telegram.
All three pools receive a monthly scrub; Sanoid retains daily and weekly snapshots.
These snapshots and database dumps are on-machine backups, not off-machine copies.

`zfs-capacity-alerts` checks `/` and all three pools every five minutes. It emails
at 70% and 90% usage for `/`, and at 75% and 90% for each pool. Usage is
`used / (used + available)`: the root check excludes reserved free blocks as
`df` does, and pool figures include child datasets and snapshots.
Persistent alerts repeat daily; each alert level clears five percentage points
below its threshold. State is root-only under `/var/lib/zfs-capacity-alerts`.
The monitor never deletes data or changes retention.

On Saturdays at 10:00, `podman-retire-images` removes superseded images
created over 30 days ago. Each must have just one name, no containers
(even stopped ones), and a container using a configured replacement from
the same repository. It keeps configured pins, parent images and volumes.
To preview, run the service's `ExecStart` command without `--apply`.

A nightly restic backup copies `fast/data`, `fast/ncdata` and `fast/sweep` from throwaway
`.zfs/snapshot/restic-backup` snapshots to `/srv/backup/restic` nightly at
23:50, keeping 7 daily, 8 weekly and 6 monthly snapshots; a monthly check reads
10% of the repository data. Every scheduled backup job pings a healthchecks.io
check on success. The overnight idle check waits for the backup jobs to finish.
`tank/archive` is not copied into the backup pool; its local Sanoid snapshots
provide version history on `tank` itself.

Predator's interactive `rm` sends files to `gtrash`; explicit native deletion
and noninteractive scripts retain their normal behavior. Nushell also supports
`rm --permanent`. Daily `gtrash-prune-mirsella` and `gtrash-prune-root` timers
permanently remove trash entries older than 30 days, based on deletion date.
Trash stays on the original filesystem. ZFS snapshots can retain trashed or
deleted blocks longer, so emptying Trash does not necessarily reclaim pool space.

`recovery-backup.service` runs on Sundays at 23:10 and retains 7 root-only
bundles in the separate `backups/data/recovery` dataset at `/srv/backup/recovery/`; `latest`
points to the newest complete bundle. Each
contains all nine current LUKS headers and UUIDs plus `system-secrets.tar` with
`/var/lib/predator-boot`, the SSH host key, the sops-nix age key
`/var/lib/sops-nix/key.txt` and `/var/lib/sbctl`.
These archives contain private keys. Restore them as root with their original permissions.

`db-backup.service` publishes Nextcloud and Immich dumps and the Nextcloud
configuration under `/srv/backup/recovery/db/latest` at 23:00.
`ente-db-backup.service` saves the Ente dump and Museum configuration under
`/srv/backup/recovery/ente/latest` at 23:05. It emails failures through Cloudflare
Email Sending without blocking the other database backups. Each job atomically
publishes `latest` and retains 7 complete bundles. Ente's objects are in `fast/data`;
the database dump and the later restic snapshot are not a single recovery point.

Ente's PostgreSQL container reads `db_password` from SOPS when initializing a
fresh database. On an existing database, stop Museum, change the `ente` role
password using PostgreSQL's interactive `\password ente`, and update the SOPS
value to match before restarting Museum. Changing the SOPS value alone leaves
the database password unchanged.

SMART lifetime counters cannot generally be cleared. The post-cable baseline and
migration snapshot manifest are saved under
`/var/lib/storage-baselines/post-cable-20261003/` on Predator. Compare future
readings with these values to distinguish new errors from the drive's history.

## Predator Ente Photos

Use `https://ente.mirsella.mooo.com` both for the web gallery and as the custom
server endpoint in the Ente Photos app. On Android, tap the welcome screen seven
times to open Developer settings. Enter the bare URL without `/api`; clients
configured with the retired `ente-api` hostname must switch to this address.

## Predator power policy

Predator stays awake overnight and when idle. Closing the lid turns off its
local display without affecting services. The unused NVIDIA GPU can power down
independently while the server runs, and manual Wake-on-LAN remains available.
