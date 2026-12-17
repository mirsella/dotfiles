{
  lib,
  rustPlatform,
  fetchFromGitHub,
  cmake,
  gitMinimal,
  perl,
  pkg-config,
  zstd,
}:
rustPlatform.buildRustPackage (finalAttrs: {
  pname = "cliproxy";
  version = "0.4.7";
  src = fetchFromGitHub {
    owner = "vayungodara";
    repo = "cliproxy-rs";
    # First upstream commit with the Claude 429 fix (#305), after v0.4.7.
    rev = if lib.versionOlder finalAttrs.version "0.4.8"
      then "943bc325b1d9044e969098051e8269f261ae9e42"
      else "v${finalAttrs.version}";
    hash = "sha256-iaaz5875qGYg7bzFvtc7TbMQfYWighutkRLf3t6QTb0=";
  };
  cargoHash = "sha256-Ei8vXR8u2aQlNcQ27mIIY6SpahrnBYuk/R8p5xc3+FY=";
  # model-catalog-retry: retry a failed models.json read with backoff and log why it
  # failed. Drop it once upstream fixes
  # https://github.com/vayungodara/cliproxy-rs/issues/306.
  patches = [ ./pace-affinity.patch ./model-catalog-retry.patch ];
  nativeBuildInputs = [ cmake gitMinimal perl pkg-config rustPlatform.bindgenHook ];
  buildInputs = [ zstd ];
  dontUseCmakeConfigure = true;
  cargoBuildFlags = [ "-p" "cliproxy" ];
  cargoTestFlags = [ "-p" "cpa-server" "--test" "claude_passthrough" "--test" "scheduler_attempts" ];
  preCheck = ''
    export PACE_ACTIVITY_DIR="$NIX_BUILD_TOP/pace-events"
    mkdir -m700 "$PACE_ACTIVITY_DIR"
  '';
  postCheck = ''
    events=("$PACE_ACTIVITY_DIR"/pace-events-*.jsonl)
    grep -q '"reason":"priority"' "''${events[@]}"
    grep -q '"failed":true' "''${events[@]}"
    if grep -Eq 'pace@example.test|fake-a' "''${events[@]}"; then
      echo "Pace event contains raw account data" >&2
      exit 1
    fi
  '';
  env.CARGO_PROFILE_RELEASE_LTO = "off";
  env.CARGO_PROFILE_RELEASE_CODEGEN_UNITS = "16";
  meta = {
    homepage = "https://github.com/vayungodara/cliproxy-rs";
    description = "Multi-account model gateway with a local usage dashboard";
    mainProgram = "cliproxy";
    platforms = [ "x86_64-linux" ];
    license = lib.licenses.mit;
  };
})
