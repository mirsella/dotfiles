# Main

## Fan control

- Keep one Rust CPU/GPU controller with D-Bus profile and resume handling.
  Curves belong in `fan-control.json`; `fancontrol.service` is shared by NixOS
  and Arch. Keep CPU die temperature as the CPU source.
- Preserve the watchdog, the independent `ExecStopPost` automatic recovery,
  and the firmware's sensor selection and Smart Fan IV curves. Keep
  `StartLimitIntervalSec=0` so a failed start keeps retrying.
- Never order the fan service after `power-profiles-daemon.service`: the fan
  unit starts before `multi-user.target`, while the profile daemon starts
  after it. The resulting boot cycle drops the fan start job.
- See [fan setup and verification](../../README.md#mains-fan-configuration).
