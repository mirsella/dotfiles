{ buildNpmPackage, fetchFromGitHub, lib, nodejs_22 }:

buildNpmPackage {
  pname = "notion-mcp-server";
  version = "2.7.0-unstable-2026-12-18";
  src = fetchFromGitHub {
    owner = "makenotion";
    repo = "notion-mcp-server";
    rev = "9508ae7c1b19baff04e247d864cf82cf42e53072";
    hash = "sha256-RPQ+neUqu5wiUOBeBZMN+dWvhb/XiWKRFTXLcuj1BoI=";
  };
  nodejs = nodejs_22;
  npmDepsHash = "sha256-LbYBizzsr6O8GxfqWOM2ca1+Qg3Zdx0x49dpyv//a0A=";
  meta = {
    description = "Notion's local MCP server for the Notion API";
    homepage = "https://github.com/makenotion/notion-mcp-server";
    mainProgram = "notion-mcp-server";
    license = lib.licenses.mit;
  };
}
