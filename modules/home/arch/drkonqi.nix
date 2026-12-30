# Each crash dialog keeps a launcher running until someone answers it. Sixteen
# fill the launcher socket, and later crash reports then hang for five minutes
# and fail. Dumps stay in coredumpctl after a dialog expires.
{
  xdg.configFile."systemd/user/drkonqi-coredump-launcher@.service.d/expire.conf".text = ''
    [Unit]
    CollectMode=inactive-or-failed

    [Service]
    RuntimeMaxSec=1h
  '';
}
