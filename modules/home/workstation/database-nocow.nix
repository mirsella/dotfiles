# Keep the agent apps' SQLite databases out of Btrfs copy-on-write. They rewrite
# small pages constantly; as COW files they had split into up to 2.7 million
# extents and more than doubled the SSD writes. The cost is that Btrfs neither
# checksums nor compresses them. See docs/workstation.md#agent-database-storage.
{ lib, pkgs, ... }:
let
  # Folder in the home directory -> its database.
  databases = {
    ".t3/userdata" = "statev2.sqlite";
    ".local/share/opencode" = "opencode.db";
    ".local/share/sleev" = "sleeve.sqlite";
  };
  lsattr = "${pkgs.e2fsprogs}/bin/lsattr";
  chattr = "${pkgs.e2fsprogs}/bin/chattr";
in
{
  # Only files created after the flag is set inherit it, so on a new install
  # this must run before the apps are installed or started.
  home.activation.databaseNoCow =
    lib.hm.dag.entryBetween [ "agentTools" "reloadSystemd" ] [ "writeBoundary" ]
      ''
        databaseIsNoCow() {
          [[ "$(${lsattr} -d "$1" 2>/dev/null | cut -d ' ' -f 1)" == *C* ]]
        }
        databaseNoCow() {
          local dir="$HOME/$1" db="$HOME/$1/$2"
          [[ -d "$dir" ]] || run mkdir -p -m 700 "$dir"
          # Other filesystems overwrite in place already and reject the flag.
          if [[ ! -d "$dir" || "$(stat -f -c %T "$dir")" != btrfs ]]; then
            return 0
          fi
          if ! databaseIsNoCow "$dir"; then
            run ${chattr} +C "$dir" || warnEcho "Could not disable copy-on-write for $dir"
          fi
          if [[ -s "$db" ]] && ! databaseIsNoCow "$db"; then
            warnEcho "$db is still copy-on-write; convert it as in docs/workstation.md#agent-database-storage"
          fi
        }
        ${lib.concatStrings (
          lib.mapAttrsToList (dir: db: ''
            databaseNoCow ${lib.escapeShellArgs [ dir db ]}
          '') databases
        )}
      '';
}
