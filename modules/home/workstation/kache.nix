{ config, lib, pkgs, ... }:
let
  # Cargo uses ~/.local/bin/kache so a cargo-installed kache cannot shadow the
  # daemon, and the managed copies in Cargo's bin keep `cargo install` from
  # replacing the frontends.
  links = {
    ".local/bin" = [ "kache" "kache-engine" ];
    ".local/share/cargo/bin" = [ "kache" "kache-engine" "kache-clang-cl" "kache-cl" ];
  };
in
{
  options.workstation.kache.maxSize = lib.mkOption {
    type = lib.types.strMatching "[0-9]+GiB";
    description = "Kache's local store limit. GC evicts below it once the store exceeds it.";
  };

  config = {
    home.packages = [ pkgs.kache ];
    home.file = lib.listToAttrs (
      lib.concatLists (
        lib.mapAttrsToList (dir: names:
          map (name: lib.nameValuePair "${dir}/${name}" {
            source = "${pkgs.kache}/bin/${name}";
            force = true;
          }) names
        ) links
      )
    );

    xdg.configFile."kache/config.toml" = {
      force = true;
      text = ''
        [cache]
        local_max_size = "${config.workstation.kache.maxSize}"
        cache_executables = false
        bypass_crates = ["mobile"]
        incremental_seed_max_size = "16GiB"
        explain_miss = true
        record_sessions = true
      '';
    };

    systemd.user.services.kache = {
      Unit.Description = "kache build cache daemon";
      Service = {
        Type = "simple";
        ExecStart = "${lib.getExe' pkgs.kache "kache"} daemon run";
        Restart = "on-failure";
        RestartSec = "5s";
        Environment = [ "KACHE_LOG=kache=info" ];
      };
      Install.WantedBy = [ "default.target" ];
    };

    systemd.user.services.kache-observe = {
      Unit.Description = "Read-only Kache reuse and physical-disk observations";
      Service = {
        Type = "oneshot";
        ExecStart = "${pkgs.host-tools}/bin/kache-observe --cache %h/.cache/kache --output %h/.local/state/kache-observations --kache %h/.local/bin/kache --config %h/.config/kache/config.toml";
        Environment = "PATH=${lib.makeBinPath [ pkgs.sqlite pkgs.btrfs-progs pkgs.coreutils pkgs.systemd ]}";
        UMask = "0077";
        Nice = 19;
        IOSchedulingClass = "idle";
        CPUQuota = "25%";
        MemoryMax = "768M";
        # The index is required; the optional extent walk has its own 45s deadline.
        TimeoutStartSec = "8min";
      };
    };
    systemd.user.timers.kache-observe = {
      Unit.Description = "Capture Kache evidence twice daily";
      Timer = {
        OnCalendar = "*-*-* 00,12:15:00";
        RandomizedDelaySec = "10min";
        Persistent = true;
      };
      Install.WantedBy = [ "timers.target" ];
    };
  };
}
