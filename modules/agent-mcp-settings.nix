{ lib }:
let
  inventory = builtins.fromJSON (builtins.readFile ../dotfiles/private_dot_config/agent-tools/mcp.json);
  directServers = command: lib.mapAttrs (name: _: {
    inherit command;
    args = [ name ];
  }) inventory.direct;
in
{
  inherit inventory directServers;
  # Hermes merges persistent settings, so write both enabled and disabled states.
  # The merge never deletes keys: remove retired servers from config.yaml by hand.
  hermesServers = command: lib.mapAttrs (name: server:
    server // { enabled = inventory.direct.${name}.enabled or true; }
  ) (directServers command);
}
