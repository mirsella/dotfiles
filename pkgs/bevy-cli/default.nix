{ lib, rustPlatform, fetchgit, pkg-config }:
rustPlatform.buildRustPackage rec {
  pname = "bevy-cli";
  version = "lint-v0.6.0-unstable-2026-12-18";
  src = fetchgit {
    url = "https://github.com/TheBevyFlock/bevy_cli";
    rev = "faedd026f29c7a6e73a769b2fec3e32401c8e887";
    hash = "sha256-pr0EOYDupfTKtYwFvLZppOD85fGueVCJNSZfqHVg1DY=";
  };
  cargoHash = "sha256-3NB0T9sSnxfjAvphKcDpTnZUlcVofgHp4Z6YqFHO4aM=";
  nativeBuildInputs = [ pkg-config ];
  doCheck = false;
}
