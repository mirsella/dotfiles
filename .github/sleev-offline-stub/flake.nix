{
  # CI stand-in for the workstation-local, private sleev-offline input.
  # It accepts the settings the workstation module sets and installs nothing.
  outputs = { ... }: {
    homeManagerModules.default = { lib, ... }: {
      options.services.sleev-offline = lib.mkOption {
        type = lib.types.attrsOf lib.types.anything;
        default = { };
      };
    };
  };
}
