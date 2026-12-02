let
  inventory = builtins.fromJSON (builtins.readFile ../dotfiles/private_dot_config/agent-tools/mcp.json);
  payload = ../secrets/agent-mcp.json;
  credentials = builtins.attrNames (builtins.listToAttrs (map (server: {
    name = server.credential;
    value = null;
  }) (builtins.filter (server: !(server.oauth or false)) (builtins.attrValues inventory.direct))));
in
home: builtins.listToAttrs (map (key: {
  name = "agent-mcp-${key}";
  value = {
    inherit key;
    sopsFile = payload;
    format = "json";
    path = "${home}/.config/agent-mcp/credentials/${key}";
    mode = "0600";
  };
}) credentials)
