{ buildGoModule, fetchFromGitHub, lib }:

buildGoModule {
  pname = "openmessage";
  version = "0-unstable-2026-12-10";
  src = fetchFromGitHub {
    owner = "MaxGhenis";
    repo = "openmessage";
    rev = "d9c6c3599589a3e81460ffa47685fcc43b9570ce";
    hash = "sha256-OTmZ17At17uqmGQyLZiABXIDOvjpFNdP3pOBiIjrsHU=";
  };
  vendorHash = "sha256-+jVDxT/lG5TxiBpuXls1e90ArLZttc1R8hxaZXimN3c=";
  subPackages = [ "." ];
  # This test reruns the gmessages fork's own suite from a module checkout,
  # which the vendored sandbox build does not have.
  checkFlags = [ "-skip=^TestGMessagesForkRejectsPayloadlessResponses$" ];
  meta = {
    description = "Google Messages, WhatsApp and Signal inbox with an MCP server";
    homepage = "https://github.com/MaxGhenis/openmessage";
    license = lib.licenses.unlicense;
    mainProgram = "openmessage";
  };
}
