{ makeRustPlatform, rust-bin, fetchgit, pkg-config, glslang, shaderc, fontconfig, freetype, libxkbcommon, wayland, libx11, libXcursor, libXi }:
let
  rust = rust-bin.stable.latest.default;
  rustPlatform = makeRustPlatform {
    cargo = rust;
    rustc = rust;
  };
in
rustPlatform.buildRustPackage {
  pname = "rioterm";
  version = "nightly-unstable-2026-12-24";
  src = fetchgit {
    url = "https://github.com/mirsella/rio";
    rev = "14a14da19819ba0941941d30d5eb5495631ef476";
    hash = "sha256-cg9yPZkZ75E4wuatfwkxIUlqFBt0tWuar4ND6pAkW/E=";
  };
  cargoHash = "sha256-FVMTImGrjDtXpY5o6uUsBeoLwoCauAZm6FZL2qpLOPc=";
  nativeBuildInputs = [ pkg-config glslang shaderc ];
  buildInputs = [ fontconfig freetype libxkbcommon wayland libx11 libXcursor libXi ];
  doCheck = false;
}
