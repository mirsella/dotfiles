{ buildGoModule, fetchFromGitHub, lib }:

buildGoModule {
  pname = "slack-mcp-server";
  version = "1.3.0-fork.2";
  src = fetchFromGitHub {
    # Return to upstream once its release covers uploads, edit and
    # delete, DM search and thread history.
    # https://github.com/korotovsky/slack-mcp-server/issues/247
    owner = "mirsella";
    repo = "slack-mcp-server";
    rev = "391c2c1bf98cbff14acd227db32486c37859b0ae";
    hash = "sha256-uvZTU5eTbX0ZusgOBzRpkeyR7YayPHieZGUVnIlARvs=";
  };
  vendorHash = "sha256-J8v/bn+aLOybBCUZkFAF9LpcYb1m50aMUV7Q0BIiK+o=";
  subPackages = [ "cmd/slack-mcp-server" ];
  meta = {
    description = "Slack MCP server with user OAuth support";
    homepage = "https://github.com/mirsella/slack-mcp-server";
    license = lib.licenses.mit;
    mainProgram = "slack-mcp-server";
  };
}
