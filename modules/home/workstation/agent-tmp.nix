# /tmp is a tmpfs, and agents kept gigabytes of leftovers there.
{ config, lib, ... }:
{
  # systemd uses the first file, by name, that mentions a path, so this /tmp
  # line replaces the 10 days in /usr/lib/tmpfiles.d/tmp.conf. The "x" paths
  # belong to servers that can run for longer than the limit.
  xdg.dataFile."agent-tmp/tmpfiles.conf".text = ''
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
