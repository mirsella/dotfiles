{
  lib,
  rustPlatform,
  util-linux,
}:
rustPlatform.buildRustPackage {
  pname = "system-upgrade";
  version = "0.1.0";

  src = lib.fileset.toSource {
    root = ./.;
    fileset = lib.fileset.unions [
      ./Cargo.toml
      ./Cargo.lock
      ./src
      ./tests
    ];
  };
  cargoLock.lockFile = ./Cargo.lock;

  nativeCheckInputs = [ util-linux ];

  meta = {
    description = "Upgrade everything installed on a host, in parallel";
    mainProgram = "system-upgrade";
    platforms = lib.platforms.linux;
  };
}
