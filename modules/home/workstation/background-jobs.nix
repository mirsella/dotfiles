# T3 gives OpenCode and every agent shell CPU weight 10 within app.slice, while
# each job an agent starts with `systemd-run --user` gets 100 there. One busy
# job then starves all sessions. Start such jobs in background.slice, systemd's
# own slice for background work, unless the caller names a slice.
{ pkgs, ... }:
{
  home.file.".local/bin/systemd-run".source = pkgs.writeShellScript "systemd-run" ''
    slice=
    for arg; do
      case $arg in
        --) break ;;
        --user) slice=--slice=background.slice ;;
        --slice* | Slice=* | -pSlice=* | --property=Slice=*) exec /usr/bin/systemd-run "$@" ;;
      esac
    done
    exec /usr/bin/systemd-run $slice "$@"
  '';
}
