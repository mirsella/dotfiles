{ buildGoModule, fetchFromGitHub, lib }:

buildGoModule {
  pname = "whatsapp-mcp";
  version = "0-unstable-2026-12-06";
  src = fetchFromGitHub {
    owner = "Sealjay";
    repo = "mcp-whatsapp";
    rev = "0623f3b0949d2b13a1c3bfa099b3c8008d002a55";
    hash = "sha256-pLq0YAyAOL5xQi6Z0HBxHcpL69e0jJOahbZU4x+MwBE=";
  };
  vendorHash = "sha256-D0N7W8y1fCV1KxQF4PJV3Qoe0z5MYMyiZb8UhJ3IkYQ=";
  subPackages = [ "cmd/whatsapp-mcp" ];
  # go-sqlite3 needs cgo.
  env.CGO_ENABLED = 1;
  meta = {
    description = "WhatsApp MCP server built on whatsmeow";
    homepage = "https://github.com/Sealjay/mcp-whatsapp";
    license = lib.licenses.mit;
    mainProgram = "whatsapp-mcp";
  };
}
