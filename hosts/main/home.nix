{ ... }:
{
  imports = [
    ../../modules/home/workstation
    (import ../../modules/home/workstation/llama-server.nix {
      contextSize = 65536;
      # IQ2_XS is the largest Qwen4 quant that stays fully on the GPU at 64K.
      qwen4 = {
        quant = "IQ2_XS";
        hashes = [
          "sha256-6orrsAOfVHO2w2GRpFtxRl32wUk1IBrqJKd6OMrFCLo="
          "sha256-SbhXrQka3hkv7ep37/u2E4U4A+x4z+8qAh0FAhBq0Ik="
        ];
      };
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
