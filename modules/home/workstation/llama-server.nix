{
  contextSize ? 16384,
  # Inkling 2 Mini Uncensored: { quant, hash }.
  inkling ? null,
  # Qwen4-35B-A3B Uncensored: { quant, hashes = [ shard1 shard2 ]; }.
  qwen4 ? null,
}:
assert inkling != null || qwen4 != null;
{
  lib,
  pkgs,
  ...
}:
let
  host = "127.0.0.1";
  port = "8080";
  baseURL = "http://${host}:${port}";
  # Checksummed models belong to the Nix closure and are fetched before activation.
  huggingFace =
    repo: rev: file: hash:
    pkgs.fetchurl {
      url = "https://huggingface.co/AtomicChat/${repo}/resolve/${rev}/${file}";
      inherit hash;
    };
  inklingFile =
    huggingFace "Inkling-2-Mini-Uncensored-GGUF" "40886ab636cabb4decf4998224f790b462ab048e"
      "Inkling-2-Mini-Uncensored-AD-${inkling.quant}.gguf"
      inkling.hash;
  qwen4Rev = "4facfd43a2c7e86ceca5197a7a20f86cee0939b5";
  qwen4Shard = index: "Qwen4-35B-A3B-Uncensored-AD-${qwen4.quant}-0000${toString index}-of-00002.gguf";
  # llama.cpp finds the second shard by name next to the first.
  qwen4Model = pkgs.linkFarm "qwen4-35b-a3b-uncensored-${qwen4.quant}" (
    lib.imap1 (index: hash: {
      name = qwen4Shard index;
      path = huggingFace "Qwen4-35B-A3B-Uncensored-GGUF" qwen4Rev (qwen4Shard index) hash;
    }) qwen4.hashes
  );
  # Atomic Chat's v6 repair adapter recovers some of the quantization loss.
  qwen4Lora =
    huggingFace "Qwen4-35B-A3B-Uncensored-GGUF" qwen4Rev "Qwen4-35B-A3B-Uncensored-Repair-LoRA.gguf"
      "sha256-O33NRD44L4OKLjmoog1Jm+4q3y8QldHpniY5dWGPsa4=";
  common = {
    load-on-startup = false;
    device = "Vulkan0";
    # Fail visibly on insufficient GPU memory instead of spilling into CPU math.
    n-gpu-layers = "all";
    fit = "off";
    ctx-size = contextSize;
    parallel = 1;
    flash-attn = "on";
    cache-type-k = "q8_0";
    cache-type-v = "q8_0";
    jinja = true;
    reasoning = "on";
    reasoning-effort = "low";
    cache-ram = 0;
    sleep-idle-seconds = 300;
  };
  preset = (pkgs.formats.ini { }).generate "llama-server-models.ini" (
    lib.optionalAttrs (inkling != null) {
      inkling-2-mini-uncensored = common // {
        model = "${inklingFile}";
      };
    }
    // lib.optionalAttrs (qwen4 != null) {
      qwen4-35b-a3b-uncensored = common // {
        model = "${qwen4Model}/${qwen4Shard 1}";
        lora = "${qwen4Lora}";
        # The second shard is only the per-layer n-gram table; read it from disk on demand.
        lazy-mode = "on";
        # Sampling recommended by the model card.
        temp = 0.7;
        top-k = 20;
        top-p = 0.9;
      };
    }
  );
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
