{ buildGoModule, fetchFromGitHub, lib }:

buildGoModule {
  pname = "openmessage";
  version = "0.3.1-unstable-2026-12-28";
  src = fetchFromGitHub {
    owner = "MaxGhenis";
    repo = "openmessage";
    rev = "5642560c494c725bc048a85d46b2ff7aacdfe22d";
    hash = "sha256-pxMVrPgja5ghlL/7WB4XvP+IFd6+AXyqvUDS5Lp/R4Y=";
  };
  vendorHash = "sha256-sJDh1I8KO704iFoRGSdfsK4jUu5X2kvEiJej0R4nkoE=";
  subPackages = [ "." ];
  # These tests rerun the gmessages fork's own suite from a module checkout,
  # which the vendored sandbox build does not have.
  checkFlags = [ "-skip=^TestGMessagesFork(RejectsPayloadlessResponses|EventHandling)$" ];
  meta = {
    description = "Google Messages, WhatsApp and Signal inbox with an MCP server";
    homepage = "https://github.com/MaxGhenis/openmessage";
    license = lib.licenses.unlicense;
    mainProgram = "openmessage";
  };
}
