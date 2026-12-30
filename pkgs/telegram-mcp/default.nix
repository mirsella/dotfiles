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
    rev = "a176be60084e1a489f908e5109f7a93dbfce09f9";
    hash = "sha256-/eKzA4UGgFJTSrCW4d4xMwWkVatRJQtA/Xtj63FnD6Q=";
  };
  cargoHash = "sha256-pQY7RalsdtgK6p2Cybd5Xbsh8axuxNgcClNQsLe9phY=";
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
