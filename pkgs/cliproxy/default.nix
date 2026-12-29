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
  version = "0.4.8";
  src = fetchFromGitHub {
    owner = "vayungodara";
    repo = "cliproxy-rs";
    rev = "v${finalAttrs.version}";
    hash = "sha256-OSGDChmGTWtpkC5s0FruDIzh3yMnhZ1RFxBmlZM9Myo=";
  };
  cargoHash = "sha256-e4kcmNSdEw0wHQBdyGBG1FK+nBJ3F8xhOV9pCnQWil8=";
  patches = [ ./pace-affinity.patch ];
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
