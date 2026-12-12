{ ... }:
{
  imports = [
    ../../modules/home/workstation
    (import ../../modules/home/workstation/llama-server.nix {
      quant = "IQ3_S";
      hash = "sha256-I6jmeSSBtvHQ661ROZ6e4qLCvoUlsJ7Rrmc3gRFZ+JI=";
      contextSize = 65536;
      # Keep IQ3_S fully offloaded at 64K on the 16 GiB GPU.
      microBatchSize = 128;
      valueCacheType = "q4_0";
    })
  ];
  programs.git.settings.user.signingkey = "E53202A06B2614A4";
  # At 150 GiB, Dec 8-11 builds recompiled 27k compiler-seconds of evicted
  # entries. An LRU replay put the knee near 215 GiB; GC frees ~35 GB per run.
  workstation.kache.maxSize = "300GiB";

  desktop.plasma = {
    screen = {
      width = 1920;
      height = 1080;
    };
    cpuTemperature = {
      sensor = "cpu/all/maximumTemperature";
      label = "CPU die temperature";
    };
    rootDisk = "18dc205e-4518-49a0-b693-290f81634fef";
    peerLoadHost = "laptop";
  };
  # The tower's power button shuts down; the laptop keeps the logout dialog.
  programs.plasma.configFile.powerdevilrc."AC/SuspendAndShutdown".PowerButtonAction = 8;
}
