{ lib, rustPlatform, fetchFromGitHub, cmake, ffmpeg }:
let
  # Match Hex's engine as well as its model, including its Parakeet vocabulary extension.
  transcribe = fetchFromGitHub {
    owner = "anomalyco";
    repo = "transcribe.cpp";
    rev = "bcb639faa4c74a2300ba19e30360cb2355b1663a";
    hash = "sha256-1VztJ0VhPTjAuk4J0NT9KapDOqplegpHOqHsTpfHXWc=";
  };
in
rustPlatform.buildRustPackage {
  pname = "hermes-parakeet";
  version = "0.1.0";
  src = lib.fileset.toSource {
    root = ./.;
    fileset = lib.fileset.unions [ ./Cargo.toml ./Cargo.lock ./src ];
  };

  cargoLock.lockFile = ./Cargo.lock;
  nativeBuildInputs = [ cmake ];
  dontUseCmakeConfigure = true;
  postPatch = ''
    ln -s ${transcribe} transcribe.cpp
  '';
  env = {
    PARAKEET_FFMPEG = lib.getExe ffmpeg;
    # Predator's Kaby Lake CPU supports AVX2, FMA and F16C. The vendored
    # AVX2 kernels need F16C to avoid their broken half-float fallback.
    TRANSCRIBE_CMAKE_ARGS = "-DGGML_NATIVE=OFF -DGGML_AVX2=ON -DGGML_FMA=ON -DGGML_F16C=ON";
  };

  meta.mainProgram = "hermes-parakeet";
}
