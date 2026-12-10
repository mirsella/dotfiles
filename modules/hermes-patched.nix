# Apply source patches to upstream's Hermes Python wheel. The pyproject.nix
# package set is passed to nix/python.nix as a function with a Python
# interpreter, so the patch goes into that scope, not the workspace lock.
{ inputs, lib, pkgs }:
{ package, patches, overrides ? { } }:
package.override (overrides // {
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
