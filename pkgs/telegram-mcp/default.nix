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
  version = "3.21.0-unstable-2026-12-31";
  src = fetchFromGitHub {
    owner = "KiaroSama";
    repo = "Numera-Telegram-mcp";
    rev = "01266fadde817c928c049fa5f3b65a2179c5b224";
    hash = "sha256-irYz4ZkVkbn0mdmWlkqrOgb2Iwyabvza6Q7jCcsiTUc=";
  };
  cargoHash = "sha256-+a6zc/xZWYLEKF6v4YSHmjsRVlugpQIWGsiiwwO9X8U=";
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
