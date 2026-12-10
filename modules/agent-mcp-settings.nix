{ lib }:
let
  inventory = builtins.fromJSON (builtins.readFile ../dotfiles/private_dot_config/agent-tools/mcp.json);
  directServers = command: lib.mapAttrs (name: _: {
    inherit command;
    args = [ name ];
  }) inventory.direct;
  # Telegram-mcp exposes ~390 tools, mostly admin, secret-chat and sticker
  # management. Hermes gets the everyday messaging subset; workstation clients
  # keep the full set.
  hermesTools.telegram = [
    "get_me" "list_chats" "get_chats" "get_chat" "get_full_chat" "get_full_user"
    "lookup_peer" "resolve_username" "resolve_phone" "search_contacts" "list_contacts"
    "get_direct_chat_by_contact" "get_history" "get_messages" "get_messages_after"
    "list_messages" "get_message_context" "get_pinned_messages" "get_saved_history"
    "list_topics" "search_messages" "search_my_chats" "search_global"
    "export_unread_messages" "mark_as_read" "send_message" "reply_to_message"
    "forward_message" "edit_message" "delete_message" "send_file" "send_voice"
    "send_reaction" "schedule_message" "save_draft" "download_media"
    "transcribe_voice" "translate" "wait_for_new_message" "mute_chat"
    "archive_chat" "safeguard_status"
  ];
  hermesToolFilter = name:
    lib.optionalAttrs (hermesTools ? ${name}) { tools.include = hermesTools.${name}; };
in
{
  inherit inventory directServers;
  # Hermes merges persistent settings, so write both enabled and disabled states.
  # The merge never deletes keys: remove retired servers from config.yaml by hand.
  # lazy: register tools from Hermes' schema cache and start the launcher only
  # on the first call; Tool Search already defers the schemas themselves.
  hermesServers = command: lib.mapAttrs (name: server:
    server // { enabled = inventory.direct.${name}.enabled or true; lazy = true; }
    // hermesToolFilter name
  ) (directServers command);
  inherit hermesToolFilter;
}
