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
  version = "3.15.0-unstable-2026-12-29";
  src = fetchFromGitHub {
    owner = "KiaroSama";
    repo = "Numera-Telegram-mcp";
    rev = "2d30ed6bb491f3ea7a7d4320c799602f7b64e491";
    hash = "sha256-D3LQ8CkTMmQIykeJVdNE9lF4GyTQKNj9CpWKHJhi6hg=";
  };
  cargoHash = "sha256-4vP3CjFqQSkD1h8ByCsvWjklMJofFxAWhkyOnZz2N3o=";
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
