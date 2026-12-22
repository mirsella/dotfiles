{ lib, rustPlatform, fetchFromGitHub, cmake, ffmpeg }:
let
  # Use Hex's transcription engine for its Parakeet vocabulary extension.
  transcribe = fetchFromGitHub {
    owner = "anomalyco";
    repo = "transcribe.cpp";
    rev = "e5570b1e4584eacfb075d245366dc22a940e0f6e";
    hash = "sha256-BSVlIvzY3bTPEZNY4VOZHfoWrwkWM644ls/diJ+9VCo=";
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
