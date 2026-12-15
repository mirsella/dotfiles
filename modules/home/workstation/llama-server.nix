{
  lib,
  pkgs,
  ...
}:
let
  host = "127.0.0.1";
  port = "8080";
  baseURL = "http://${host}:${port}";
  # OpenCode's model limit in the chezmoi template must match.
  contextSize = 65536;
  # Checksummed models belong to the Nix closure and are fetched before activation.
  huggingFace =
    file: hash:
    pkgs.fetchurl {
      url = "https://huggingface.co/AtomicChat/Qwen4-35B-A3B-Uncensored-GGUF/resolve/4facfd43a2c7e86ceca5197a7a20f86cee0939b5/${file}";
      inherit hash;
    };
  # IQ2_XS is the largest quant that stays fully on main's 16 GiB GPU at 64K.
  shard = index: "Qwen4-35B-A3B-Uncensored-AD-IQ2_XS-0000${toString index}-of-00002.gguf";
  # llama.cpp finds the second shard by name next to the first.
  model = pkgs.linkFarm "qwen4-35b-a3b-uncensored-IQ2_XS" (
    lib.imap1 (index: hash: {
      name = shard index;
      path = huggingFace (shard index) hash;
    }) [
      "sha256-6orrsAOfVHO2w2GRpFtxRl32wUk1IBrqJKd6OMrFCLo="
      "sha256-SbhXrQka3hkv7ep37/u2E4U4A+x4z+8qAh0FAhBq0Ik="
    ]
  );
  # Atomic Chat's v6 repair adapter recovers some of the quantization loss.
  lora =
    huggingFace "Qwen4-35B-A3B-Uncensored-Repair-LoRA.gguf"
      "sha256-O33NRD44L4OKLjmoog1Jm+4q3y8QldHpniY5dWGPsa4=";
  preset = (pkgs.formats.ini { }).generate "llama-server-models.ini" {
    qwen4-35b-a3b-uncensored = {
      load-on-startup = false;
      device = "Vulkan0";
      # Fail visibly on insufficient GPU memory instead of spilling into CPU math.
      n-gpu-layers = "all";
      fit = "off";
      model = "${model}/${shard 1}";
      lora = "${lora}";
      # The second shard is only the per-layer n-gram table; read it from disk on demand.
      lazy-mode = "on";
      ctx-size = contextSize;
      parallel = 1;
      flash-attn = "on";
      cache-type-k = "q8_0";
      cache-type-v = "q8_0";
      jinja = true;
      reasoning = "on";
      reasoning-effort = "low";
      # Sampling recommended by the model card.
      temp = 0.7;
      top-k = 20;
      top-p = 0.9;
      # Keeps the session's prompt state while a short side request with a different prompt
      # uses the single slot, so the next step resumes instead of re-reading the conversation.
      cache-ram = 2048;
      sleep-idle-seconds = 300;
    };
  };
in
{
  # The router lists the models at login; only an inference request loads weights.
  systemd.user.services.llama-server = {
    Unit = {
      Description = "Local model inference (Vulkan/RADV)";
      # A restart drops the weights an inference request has loaded.
      X-SwitchMethod = "keep-old";
      # Bound router restart loops; model failures are reported by the inference API.
      StartLimitIntervalSec = "5min";
      StartLimitBurst = 3;
    };
    Service = {
      Type = "exec";
      # Keep unrelated cached GGUFs (such as Handy's speech model) out of this router.
      CacheDirectory = "llama-server";
      Environment = [
        "LLAMA_CACHE=%C/llama-server"
      ];
      ExecStart = lib.escapeShellArgs [
        (lib.getExe' pkgs.llama-vulkan "llama-server")
        "--models-preset"
        "${preset}"
        "--models-max"
        "1"
        "--models-autoload"
        "--host"
        host
        "--port"
        port
        "--no-ui"
        "--cors-origins"
        baseURL
      ];
      # Wait for the inference API to be ready before OpenCode starts.
      ExecStartPost = lib.escapeShellArgs [
        "/usr/bin/curl"
        "--fail"
        "--silent"
        "--show-error"
        "--retry"
        "30"
        "--retry-connrefused"
        "--retry-delay"
        "1"
        "--max-time"
        "2"
        "${baseURL}/health"
      ];
      # systemd owns the total readiness deadline; curl bounds each probe.
      TimeoutStartSec = "30s";
      Restart = "on-failure";
      RestartSec = 10;
    };
    Install.WantedBy = [ "default.target" ];
  };
}
