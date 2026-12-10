{ makeRustPlatform, rust-bin, fetchFromGitHub, lib }:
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
  version = "3.6.2-unstable-2026-12-05";
  src = fetchFromGitHub {
    owner = "KiaroSama";
    repo = "Telegram-mcp";
    rev = "69e205a72568bcc4a5ebfd9867c0089ec3352d87";
    hash = "sha256-YJCOSPCoNz5iHWhCar/IIEq0dbL8fNdgTAtn/ix2Alk=";
  };
  cargoHash = "sha256-SNmInK5wZsc5IXKeV5z5Ivcoese82UxGQx5PEfWdqiY=";
  cargoBuildFlags = [ "--bin" "telegram-mcp" ];
  cargoTestFlags = [ "--bin" "telegram-mcp" ];
  # At full optimization the generated grammers-tl-types crate exceeds
  # Predator's 7 GiB during its daily upgrade.
  postPatch = ''
    cat >> Cargo.toml <<'EOF'

    [profile.release.package.grammers-tl-types]
    opt-level = 1
    codegen-units = 16
    EOF
  '';
  env = {
    CARGO_PROFILE_RELEASE_CODEGEN_UNITS = "16";
    CARGO_PROFILE_RELEASE_LTO = "off";
  };
  meta = {
    description = "Native Rust Telegram MCP server powered by grammers";
    homepage = "https://github.com/KiaroSama/Telegram-mcp";
    license = lib.licenses.gpl3Plus;
    mainProgram = "telegram-mcp";
  };
}
