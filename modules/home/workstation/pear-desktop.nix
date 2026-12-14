# Pear Desktop (YouTube Music) comes from the AUR. Chezmoi's hooks run
# pear-settings to sync its portable preferences; see docs/workstation.md.
{ pkgs, ... }:
{
  home.file.".local/bin/pear-settings".source = pkgs.writeShellScript "pear-settings" ''
    exec ${pkgs.host-tools}/bin/host-tools pear-settings "$@"
  '';
}
