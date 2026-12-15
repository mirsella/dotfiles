{
  inputs,
  lib,
  pkgs,
  ...
}:
{
  imports = [
    inputs.hermes-agent.homeManagerModules.default
    ../../modules/home/workstation
    (import ../../modules/home/workstation/llama-server.nix {
      inkling = {
        quant = "IQ3_S";
        hash = "sha256-I6jmeSSBtvHQ661ROZ6e4qLCvoUlsJ7Rrmc3gRFZ+JI=";
      };
    })
  ];
  programs.hermes-agent.enable = true;
  services.hermes-agent = {
    enable = true;
    # Stamp the pinned release; upstream's default reports v0.0.0.
    package = import ../../modules/hermes-patched.nix { inherit inputs lib pkgs; } {
      package = inputs.hermes-agent.packages.${pkgs.stdenv.hostPlatform.system}.default;
      overrides = { inherit (import ../../modules/hermes-release.nix { inherit inputs lib; }) version; };
      patches = [ ../../modules/hermes-lazy-mcp-cache.patch ];
    };
  };
  programs.git.settings.user.signingkey = "E88ECCA3AA187BC1";
  # 150 GiB evicted little here; the extra 50 GiB is cheap headroom.
  workstation.kache.maxSize = "200GiB";

  desktop.plasma = {
    screen = {
      width = 1504;
      height = 1003;
    };
    cpuTemperature = {
      sensor = "lmsensors/cros_ec-isa-000c/temp4";
      label = "CPU temperature";
    };
    rootDisk = "a843fb85-bef1-48c5-93b4-47cc00c2fe62";
    peerLoadHost = "main";
  };
  programs.plasma.configFile.kscreenlockerrc.Authenticators.Fingerprint = true;
  services.adb-wireless.serials = [ "188b31ee" "A20AAFYS0202" ];

  home.file.".local/share/arch-uki" = {
    source = import ../../arch/laptop-boot.nix { inherit pkgs lib; };
  };

  systemd.user.services.ryzenadj-laptop = {
    Unit = {
      Description = "Maintain RyzenAdj limits and recover stuck performance throttling";
      # After a kernel upgrade, ryzen_smu exists only for the new kernel until
      # reboot; give up instead of retrying modprobe every 5 s indefinitely.
      StartLimitIntervalSec = 120;
      StartLimitBurst = 5;
    };
    Service = {
      Type = "simple";
      ExecStartPre = "/usr/bin/sudo -n /usr/bin/modprobe ryzen_smu";
      ExecStart = "${lib.getExe pkgs.host-tools} ryzenadj --watch";
      Environment =
        [ "PATH=/usr/bin:/bin" "DBUS_SESSION_BUS_ADDRESS=unix:path=%t/bus" ];
      Restart = "on-failure";
      RestartSec = 5;
      StateDirectory = "ryzenadj-laptop";
      StateDirectoryMode = "0700";
    };
    Install.WantedBy = [ "default.target" ];
  };
}
