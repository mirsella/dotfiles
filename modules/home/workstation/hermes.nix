{ inputs, lib, pkgs, ... }:
{
  imports = [ inputs.hermes-agent.homeManagerModules.default ];
  programs.hermes-agent.enable = true;
  services.hermes-agent = {
    enable = true;
    # Stamp the pinned release; upstream's default reports v0.0.0.
    package = import ../../hermes-patched.nix { inherit inputs lib pkgs; } {
      package = inputs.hermes-agent.packages.${pkgs.stdenv.hostPlatform.system}.default;
      overrides = { inherit (import ../../hermes-release.nix { inherit inputs lib; }) version; };
      patches = [ ../../hermes-lazy-mcp-cache.patch ];
    };
  };
}
