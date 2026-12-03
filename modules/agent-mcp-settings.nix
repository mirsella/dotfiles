{ lib }:
let
  inventory = builtins.fromJSON (builtins.readFile ../dotfiles/private_dot_config/agent-tools/mcp.json);
  directServers = command: lib.mapAttrs (name: _: {
    inherit command;
    args = [ name ];
  }) inventory.direct;
  renamedWorkServers = map (name: "${name}-work") [
    "gmail" "google-calendar" "google-chat" "google-docs" "google-drive"
    "google-people" "google-sheets" "google-slides" "google-tasks" "notion"
  ];
in
{
  inherit inventory directServers renamedWorkServers;
  # Hermes merges persistent settings, so write both enabled and disabled states.
  hermesServers = command: lib.mapAttrs (name: server:
    server // { enabled = inventory.direct.${name}.enabled or true; }
  ) (directServers command) // lib.genAttrs renamedWorkServers (_: { enabled = false; });
}
