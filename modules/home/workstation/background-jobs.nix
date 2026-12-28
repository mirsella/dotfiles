# T3 gives OpenCode and every agent shell CPU weight 10 within app.slice, while
# each job an agent starts with `systemd-run --user` gets 100 there. One busy
# job then starves all sessions. Start such jobs in background.slice, systemd's
# own slice for background work, unless the caller names a slice.
#
# systemd-run also passes a variable named without a value on as an empty one
# when it is not set. An empty RUSTC_WRAPPER makes Cargo skip Kache, so leave
# such variables out. Arguments after -- belong to the job and stay as they are;
# without -- the job's own --setenv=NAME looks the same and is dropped too.
{ pkgs, ... }:
{
  home.file.".local/bin/systemd-run".source = pkgs.writeShellScript "systemd-run" ''
    options=1
    for arg; do
      shift
      case $options$arg in
        1--) options= ;;
        1--setenv=*=*) ;;
        1--setenv=*) ${pkgs.coreutils}/bin/printenv -- "''${arg#--setenv=}" >/dev/null || continue ;;
      esac
      set -- "$@" "$arg"
    done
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
