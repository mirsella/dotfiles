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
  version = "3.20.0-unstable-2026-12-31";
  src = fetchFromGitHub {
    owner = "KiaroSama";
    repo = "Numera-Telegram-mcp";
    rev = "a1197ccbcf89ac730358538826863b2c98abb6ec";
    hash = "sha256-Kd/VsDZ48Lmuqrn2EMv1f0Yar0S+gyl/KPzN9CgmpVw=";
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
