{ lib, rustPlatform }:
rustPlatform.buildRustPackage {
  pname = "slack-mcp";
  version = "0.1.0";
  src = lib.fileset.toSource {
    root = ./.;
    fileset = lib.fileset.unions [
      ./Cargo.toml
      ./Cargo.lock
      ./src
    ];
  };
  cargoLock.lockFile = ./Cargo.lock;
  meta = {
    description = "Slack MCP server that acts as one user";
    mainProgram = "slack-mcp";
    platforms = lib.platforms.linux;
  };
}
