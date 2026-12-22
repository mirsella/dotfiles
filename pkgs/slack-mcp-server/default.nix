{ buildGoModule, fetchFromGitHub, lib }:

buildGoModule {
  pname = "slack-mcp-server";
  version = "1.3.0-fork.1";
  src = fetchFromGitHub {
    # Return to upstream once its release covers uploads, DM search and thread history.
    # https://github.com/korotovsky/slack-mcp-server/issues/247
    owner = "mirsella";
    repo = "slack-mcp-server";
    rev = "edff484444adcc8a1d215266cb07897052c25875";
    hash = "sha256-6oJJG4PegNVTAzBaiKVyTjHFw9cA0BYNJTEgkB4jiAw=";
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
