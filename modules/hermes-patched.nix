# Apply source patches to upstream's Hermes Python wheel. The pyproject.nix
# package set is passed to nix/python.nix as a function with a Python
# interpreter, so the patch goes into that scope, not the workspace lock.
{ inputs, lib, pkgs }:
{ package, patches, overrides ? { } }:
let
  # Hermes patches a 0.19.2 header bug. Older nixpkgs patchelf (0.15.2) lacks
  # the bug and 0.19.3 includes the fix; the patch applies to neither. Scope
  # this to Hermes PM.
  pmPatchelf = if lib.versionOlder pkgs.patchelf.version "0.19"
    || lib.versionAtLeast pkgs.patchelf.version "0.19.3" then
    pkgs.patchelf // { overrideAttrs = _: pkgs.patchelf; }
  else pkgs.patchelf;
in
package.override (overrides // {
  pmPackages = lib.filterAttrs (_: lib.isDerivation) (
    pkgs.callPackage "${inputs.hermes-agent}/nix/pm-packages.nix" { patchelf = pmPatchelf; }
  );
  callPackage = file: arguments:
    if toString file == "${inputs.hermes-agent}/nix/python.nix" then
      pkgs.callPackage file (arguments // {
        callPackage = dependency: args:
          let
            result = pkgs.callPackage dependency args;
            patchRuntime = _: prev: {
              hermes-agent = prev.hermes-agent.overrideAttrs (old: {
                patches = (old.patches or [ ]) ++ patches;
              });
            };
          in
          if builtins.isFunction dependency && args ? python then result // {
            overrideScope = extensions:
              result.overrideScope (lib.composeExtensions extensions patchRuntime);
          } else result;
      })
    else pkgs.callPackage file arguments;
})
