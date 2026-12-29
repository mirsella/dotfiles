{ buildGoModule, fetchFromGitHub, lib }:

buildGoModule {
  pname = "whatsapp-mcp";
  version = "0.10.1-unstable-2026-12-16";
  src = fetchFromGitHub {
    owner = "Sealjay";
    repo = "mcp-whatsapp";
    rev = "8878f9ee5e7764aff38cf190c0c97f1c6d0418cc";
    hash = "sha256-DF9BR2M5QDz3f6XYNGIlNthffrQp9jd1eT16ncEwyjE=";
  };
  vendorHash = "sha256-ckoBtxoRZ2ud+3am1+lmC4kH/bUWQisXNkY2vjpdF4Y=";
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
