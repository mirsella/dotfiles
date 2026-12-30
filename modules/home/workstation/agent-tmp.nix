# /tmp is a tmpfs. OpenCode tells every agent to prefer /tmp/opencode, after the
# rules in AGENTS.md, so agents kept gigabytes of leftovers in RAM. It follows
# symlinks before naming the folder, so the link also corrects that prompt.
{ config, lib, ... }:
let
  user = config.home.username;
in
{
  # systemd uses the first file, by name, that mentions a path, so this /tmp
  # line replaces the 10 days in /usr/lib/tmpfiles.d/tmp.conf. "L" leaves an
  # existing /tmp/opencode alone: the link appears at the next boot. The "x"
  # paths belong to servers that can run for longer than the limit.
  xdg.dataFile."agent-tmp/tmpfiles.conf".text = ''
    d /var/tmp/opencode 0700 ${user} ${user} 3d
    L /tmp/opencode - - - - /var/tmp/opencode
    q /tmp 1777 root root 3d
    x /tmp/.bun-*
    x /tmp/t3-token-*
    x /tmp/effect-proxy-*
  '';

  home.activation.agentTmp = lib.hm.dag.entryAfter [ "writeBoundary" ] ''
    run /usr/bin/sudo -n /usr/bin/install -Dm644 \
      ${config.xdg.dataFile."agent-tmp/tmpfiles.conf".source} \
      /etc/tmpfiles.d/agent-tmp.conf
  '';
}
