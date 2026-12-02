{ buildNpmPackage, fetchFromGitHub, lib, nodejs_22 }:

buildNpmPackage {
  pname = "notion-mcp-server";
  version = "2.6.1";
  src = fetchFromGitHub {
    owner = "makenotion";
    repo = "notion-mcp-server";
    rev = "cf16e5c20bfbfb98ecec1227f210ef0ae3abebe5";
    hash = "sha256-vJIT5eWbNbYezEF5qmP3yaQliyWiySzEvDIIfVmXtvk=";
  };
  nodejs = nodejs_22;
  npmDepsHash = "sha256-yRKi9SH7dVfSk1PDuEU6sv+uj0Otq3eCqkp4nBMbCxY=";
  meta = {
    description = "Notion's local MCP server for the Notion API";
    homepage = "https://github.com/makenotion/notion-mcp-server";
    mainProgram = "notion-mcp-server";
    license = lib.licenses.mit;
  };
}
