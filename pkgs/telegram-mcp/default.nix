{ makeRustPlatform, rust-bin, fetchFromGitHub, lib, aws-lc, pkg-config, sqlite }:
let
  # Upstream tracks the newest stable release (rust-toolchain.toml).
  rust = rust-bin.stable.latest.default;
  rustPlatform = makeRustPlatform {
    cargo = rust;
    rustc = rust;
  };
in
rustPlatform.buildRustPackage {
  pname = "telegram-mcp";
  version = "3.15.2-unstable-2026-12-30";
  src = fetchFromGitHub {
    owner = "KiaroSama";
    repo = "Numera-Telegram-mcp";
    rev = "f9cfde2acdcbf303d07191df666eb3e8f131a274";
    hash = "sha256-TK/okFp6iTQF5lueKMwszBeIQ1yHpGDPSXZkKVgXNcA=";
  };
  cargoHash = "sha256-dM2Ef6o4c70fZOWD27YiNTMBonsNVphJ4t7iDi9RZNY=";
  nativeBuildInputs = [ pkg-config ];
  buildInputs = [ aws-lc sqlite ];
  cargoBuildFlags = [ "--bin" "Numera-Telegram-mcp" ];
  cargoTestFlags = [ "--bin" "Numera-Telegram-mcp" ];
  meta = {
    description = "Native Rust Telegram MCP server powered by grammers";
    homepage = "https://github.com/KiaroSama/Numera-Telegram-mcp";
    license = lib.licenses.gpl3Plus;
    mainProgram = "Numera-Telegram-mcp";
  };
}
