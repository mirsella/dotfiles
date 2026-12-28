# Main's fans and lighting

## Main's fan configuration

Main runs one Rust daemon, `host-tools fan-control run`, under
`fancontrol.service`. It reads Ryzen die temperature, AMD GPU edge temperature
and fan feedback directly from hwmon every second. The same process follows
power-profile changes and resume events over D-Bus. Profile changes update the
curve without restarting or reinitializing PWM; resume rediscovers sensor paths
and restores manual control. No Bash controller, GPU helper process or separate
profile watcher is involved.

`hosts/main/fan-control.json` defines the four controlled channels. Three
readings are averaged; a raw CPU or GPU reading at its upper threshold bypasses
averaging and immediately requests maximum cooling. Reloading clears the history.

The CPU group stops below its threshold. `start_hysteresis` adds 3°C before
stopped fans start again; spinning fans stay on until the stop threshold.
The minimum spinning duty is 20%, with a nonblocking 30% start kick for one second.

- Power Saver stops at 75°C, starts at 78°C and reaches its 70% cap at 90°C.
- Balanced stops at 65°C, starts at 68°C and reaches 100% at 85°C.
- Performance stops at 65°C, starts at 68°C and reaches 100% at 80°C.

Power Saver caps every channel at 70%, including the emergency response. In
that profile power-profiles-daemon already disables CPU boost (3.4 GHz base
clock). On 2026-12-28 a sustained all-core AES load drew 105 W and settled near
79°C with the CPU fans at about 660 RPM, whether the case floor was 20% or 30%.
An earlier full-load measurement was 96 W and 62°C with those fans stopped.
Lower clock caps were measured and rejected: 2.8 GHz still
draws 88 W and 2.2 GHz 82 W, because the I/O die's share is fixed. At 90°C the
CPU throttles itself, so the lower cap costs speed, not safety.

`case_fans.channels` never stop. Their floor is `case_fans.minimum_duty` (30%,
about 640 RPM) unless a profile sets `case_minimum_duty`; Power Saver uses 20%,
about 430 RPM. A stopped fan still starts at `start_duty`. The chipset idles at
58–60°C, right at the steps of its own fan, which Linux cannot control: about
1960, 2470 and 2880 RPM. A lower floor can tip it to the next step, but does not
always: at 20% it has idled at both 2470 and 2880 RPM.

These channels follow whichever requests more airflow: the CPU curve or GPU edge
temperature, rising from the floor at 50°C to the profile's maximum at 80°C. GPU
demand is mapped onto the CPU curve's scale before taking the maximum and
averaging. The CPU group follows only CPU temperature; the GPU keeps control of
its own fans.

The explicit role assignment uses channel 2 for the usual ASUS/Nuvoton CPU_FAN
mapping and channels 1, 3 and 4 for case airflow. Individual PWM/RPM control was
checked, but Linux exposes no physical header labels on this board. The reported
wiring puts the NH-D15 on CPU_OPT and the rear case fan on CPU_FAN. Those headers
share control, so that rear fan follows the CPU group's stop/start curve too.
Confirm the cabling when changing fans and update the case channel list if needed.

Each start validates the sensor labels and curve. Invalid or missing sensor data,
invalid fan feedback, failed writes or a fan reporting zero RPM for five seconds
while commanded to spin fail the daemon. Normal exits restore motherboard
automatic control through a Rust recovery guard. Independently, systemd's `ExecStopPost` runs
`host-tools fan-control automatic`, which needs neither the JSON curve nor
Linux temperature providers or D-Bus. It switches each controlled channel to
NCT6798 Smart Fan IV (PWM enable mode 5), using the firmware's existing sensor
selection and hardware curve. The daemon leaves those settings intact. Stopping
the service, including during shutdown, therefore hands control to the motherboard.

The daemon sends systemd a watchdog heartbeat only after a successful control
sample. A stalled loop is killed after ten seconds, then the independent recovery
hook runs. Unrequested exits restart after two seconds, with the start rate limit
disabled so recovery keeps retrying. An explicit systemctl stop leaves the
motherboard in control. This protects against a hung process as well as an exit;
it cannot keep running after an operating-system or hardware failure.

Keep CPU die temperature as the daemon's source: this board's NCT6798 hardware
curve engine cannot select its separate Ryzen TSI input through the driver.
The motherboard fallback uses its firmware-selected sensor instead; its readings
and curve differ from the daemon's CPU/GPU control. The retained firmware curve
on channels 1–4 rises from 60% at 30°C to 100% at 70°C on that sensor.

`hosts/main/fancontrol.service` holds the controller and channel arguments.
It must not depend on `power-profiles-daemon.service`: that daemon is ordered
after `multi-user.target`, while the fan service starts before that target.
Adding the dependency creates a boot ordering cycle. The Rust daemon reads and
subscribes to power profiles over D-Bus, retrying startup if the provider is not ready.

The controller needs `k10temp` for CPU temperature and `nct6775` for fan
control: list both modules in `HWMON_MODULES` in `/etc/conf.d/lm_sensors` and
keep `lm_sensors.service` enabled. Pin `host-tools` for root units as in
[Custom service programs](rebuild.md#custom-service-programs), then install:

```sh
sudo install -m 0644 hosts/main/fan-control.json /etc/main-fan-control.json
sudo install -m 0644 hosts/main/fancontrol.service /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl enable --now fancontrol.service
```

After editing the curve, reinstall the JSON and run
`sudo systemctl reload fancontrol.service`. Systemd sends SIGHUP; the daemon
acknowledges completion after validating and applying the new configuration.
Restart the service after replacing its binary or unit. Current profile, raw
temperatures, requested PWM and sampled RPM are available in the root-only
`/run/main-fan-control/status.json`. Home Manager does not own this system service.

## Main's RGB lighting

`hosts/main/main-rgb.service` keeps the Corsair Vengeance RGB Pro DIMMs and
ASUS Aura lighting off. OpenRGB controls only the RAM, using a saved Color
Pulse effect with both colors black and brightness zero. Custom black leaves
these DIMMs white; Direct black does not replace the saved effect. Liquidctl
blanks all Aura RGB/ARGB channels. The private OpenRGB configuration disables
Aura detection to avoid opening the same USB controller twice. Fan speeds are
unchanged.

The oneshot runs at boot and after the suspend, hibernate, hybrid-sleep and
suspend-then-hibernate targets complete. It exits after each run so the next
wake can start it again. No lighting commands run before sleep or during
shutdown, and no RGB daemon runs.
A separate Corsair USB lighting hub has not been detected; lighting on an
undetected controller is not covered.

Keep the existing `openrgb` and `liquidctl` packages and install the unit:

```sh
sudo install -m 0644 hosts/main/main-rgb.service /etc/systemd/system/
sudo install -Dm0644 hosts/main/OpenRGB.json /etc/main-rgb/OpenRGB.json
sudo systemctl daemon-reload
sudo systemctl enable --now main-rgb.service
```

The dedicated configuration retains the disabled keyboard/mouse detectors from
main's working OpenRGB settings. Default detection crashes OpenRGB 1.0 in
hidapi cleanup on main. The configuration is copied into the private
state directory before each start; the interactive OpenRGB settings stay separate.
Arch's existing `rgb-off.service` remains responsible for blanking other
peripherals at boot, before this job. Actual standby darkness still
needs a physical check; motherboard firmware can have separate standby-lighting
settings.
