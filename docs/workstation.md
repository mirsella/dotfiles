# Workstations

## Workstation load

Run `peer-load` on either workstation to check the other one. Specify `main`,
`laptop`, or `predator` to check one machine, or use `peer-load --all` to
compare all three. It prints the one-minute Linux load average divided by
online logical CPUs as a percentage. Lower means less load
relative to that machine's CPU count; `100%` is one task per logical CPU on
average, and the number can go higher. This is not CPU utilization or memory
usage: Linux load also includes tasks in uninterruptible waits, such as disk I/O.

The **Computer Load** desktop widget shows all three machines and a rolling
30-minute load chart. The bar under each host shows current RAM usage:
total memory minus Linux's `MemAvailable`, as a percentage of total memory.
`peer-load --json` reads both metrics locally and over one SSH connection
per remote host. **Keyboard Battery** shows
charge for both ZMK halves and keeps 14 days of history on each workstation,
including across Plasma restarts. After the first one-point drop, each half
shows a remaining-time range. A detected recharge starts a new estimate. The
range reflects the resolution of the whole-percent gauge, so it narrows as
more discharge is observed; it is not a guarantee about future usage. The
estimate includes elapsed idle and sleep time. Both widgets refresh every
30 seconds and leave gaps when readings are missing. The load chart starts
fresh when Plasma restarts.

## Pace

In [local mode](agents.md#choosing-a-gateway), each app uses its own login.
Pace hides shared balances and account controls. On Predator, the panel
shows Claude and OpenAI. `40% −10%` means 40% remains where
50% would be on pace. Each plan's target balance falls at a constant
rate from 100% at the start of the week to 0% fifteen minutes before
its reported reset. A 21:00 reset means a 20:45 target. Past habits
never change this target. Claude combines balances and differences by price:
Max counts as half of Ultra. Pace doesn't measure the ratio, because other
people and machines also use these accounts outside the gateway.

Click for each plan's balance, estimated time to zero and next reset.
Times are local. The graph covers exactly seven days ending at the
latest reset. Solid lines connect readings, dots show the latest
balances and dashed lines project spending. The chart treats full Ultra
and OpenAI accounts as 100% each and Max as 50%. The cards and individual hover readings still show the percentage
of each balance left. Lines disappear at zero. Each reset lifts the line by
the amount that plan regains. Hover to inspect the individual balances
along the curve. Between readings, the chart interpolates. If a meter
is missing, the combined balance stays blank.

The shaded area under the Claude forecast shows how much each plan
contributes to the balance: peach for Ultra, mint for Max. In the open
applet, **New chats** shows which plan would take a session at each point.
Red means neither plan is available. The compact previews show the same
shading and an unlabeled strip, where quick switches appear as alternating
colors and waits of a few hours may not show.
Changing modes can move work between plans without changing
the total. If Max is empty, every mode uses Ultra until Max refills.

A plan with a five-hour limit always shows it. **Not started** means the
next window begins with your next message. **Banked** shows how long you have
to use a banked limit reset, if a plan has one. Use it in Claude under
Settings > Usage.

Pace assumes you use a banked weekly reset just before it expires. Pacing,
the default new-chat routing and the forecast treat that moment as the
plan's next refill, then return to the real weekly reset, which **Reset**
still shows. Pace never uses a reset for you. Once you use one, Pace ends the
plan's CLIProxy cooldown at its next check so new chats can go there again.

**Runs out** predicts when each plan will run out. **Downtime** is the longest
predicted stretch in the chart when weekly or five-hour limits block every plan
for a provider, and when it starts. Hover over it for the cause and the total.
**Est. cut** estimates how much less work to do to keep every wait within an hour. Shorter waits aren't shown in red. **Runs out** is
red when a plan ends early, except for Max while Ultra keeps waits within that
hour.
For OpenAI, Pace only forecasts usage. A dash means no cut is suggested. **Unavoidable**
means even stopping your own usage wouldn't be enough.
The graph and estimates use the same simulation. It
rechecks the selected policy every ten minutes and at caps and resets.
Other people's usage stays on the original account. Pace uses the last
two completed ten-minute request counts to estimate your active chat mix,
then shifts that mix toward the preferred plan over an hour. It switches
immediately if a plan runs out. This approximates affinity; it can't know
which chats you'll keep open or which will qualify for a move.

Pace respects reported five-hour caps immediately. It learns how fast each
Claude plan uses its five-hour allowance relative to its weekly balance
from paired readings within the same windows. It starts projecting future
caps once at least two windows cover 50 five-hour points in total. Until
then it uses only the known window and lets the clock catch up to usage.

**You / rest** splits measured consumption into two shares totaling 100%.
Hover for the original weekly quota points, dates and coverage. Pace compares
ten-minute periods with successful requests to quiet periods. Predator
counts both workstations together. Hover to see how many direct Sleev calls
each workstation contributed to those periods. Every five minutes while
Predator is selected, `pace-direct` sends a week of completed ten-minute
counts and hashed login IDs. It skips relay traffic, failed calls and calls
without output. Sleev doesn't record the login for each call. Pace assumes
the current login for the initial week and starts fresh on a login change.
Direct usage counts as yours. When there were no relay calls on a plan,
its spending stays on that plan in the forecast, even if you switch routes.
Pace subtracts the quiet rate from active periods. The remainder
can include other users, untracked clients and delayed meter updates.
On Predator the tooltip estimates the part of "rest" due to Hermes when
it uses the same Ultra login. Every five minutes a separate service exports
assistant message counts in ten-minute intervals, not their content. Periods with both your activity
and Hermes activity stay in "rest" without assigning either a share.
Pace needs at least six hours of paired readings, including an hour of
quiet, in the current cycle. If you made calls in only one to five of the
ten-minute periods, it shows "—" until there are six. Without a split the
forecast treats the account's demand as yours.

Hover over **Runs out** to compare the first empty reading with the
15-minute target and the forecast made about a day earlier. The actual
depletion happened between the last available and first empty readings.
Pace skips timing errors across gaps over ten minutes or when it first
sees a plan already empty. If a plan lasts, it shows the last balance
before refill. Pace keeps twelve completed weeks per account. After four
weeks with comparable times it shows the 80th percentile of the absolute
day-ahead errors, so you can judge how precise the estimate is.

Pace reads [CLIProxy](agents.md#cliproxy) every five minutes. The panel and
desktop share one refresh timer, report, forecast and routing selection.
If a check fails, such as at login before the network is up, both show
**Not connected** and retry after two seconds, backing off to every 30.
The gateway can reuse a meter snapshot for four minutes. Predator also checks priority every
minute against the latest gateway signals. A confirmed, fully spent Claude
week can be reused for 30 minutes at most, never across its reset or while
a banked reset could clear it.

Balances show one decimal. Claude reports its own, so Pace only lets a
rounded gateway header replace that reading once it's at least a point higher.
OpenAI reports whole percents, rounded up. Pace estimates its decimal from
the gateway work since the last change and the work recent points took. The
estimate stays within the reported point and only affects the balance and
forecast. After a gap of over two hours, Pace shows the reported value until
the next change. Use outside the gateway makes the estimate less exact.

A manual
refresh fetches the latest report from Predator. Countdown ticks don't rerun
the forecast. Only the open popup needs the cut estimate.

After an hour of readings Pace can project the average since reset. Once it has a full day,
it learns when the account tends to be busy or quiet. It keeps up to 28 days
in `/var/lib/cliproxy/.cliproxy-rs/pace-history.json` on Predator and gives readings three days ago
half the weight of today's. Readings and request counts keep ten-minute detail
throughout, which shows how much other people use Ultra while you're idle.
Weekdays and weekends get separate hourly patterns once each has six weighted
hours of readings. Pace compares
six-hour predictions with later readings and adjusts future demand by up
to 30% either way. It skips resets, corrections and capped periods.
Pace also scores predicted balances at six hours, one day and just before
reset. These scores don't affect routing. A plan change starts a new history.

**Claude →** shows the likely account for the next conversation.
Both workstations read the same report and send policy changes directly to
Predator over HTTPS. The default is **Paced reset**. **Max first** and
**Ultra first** prefer that account while it's available.

With six hours of paired readings in the past week, including a quiet
hour before the most recent hour and a reading in the past 30 minutes,
Pace learns your combined Claude workload separately from other Ultra
usage. It reserves room for other users and the larger of near-term
Ultra chats and work Max can't absorb before its weekly or five-hour
reset. Without enough data it uses the whole Ultra forecast. An unusual
increase across at least two quiet ten-minute periods adds up to five
points of temporary protection, fading over an hour.

**Paced reset** starts with the plan that refills first, but diverts
new chats if that plan looks likely to run out too soon. If Max refills
first and Ultra can cover the work until then, it uses Max up instead. If ongoing chats
would still empty it before its target, Pace can move a small chat on
its next turn. For example, Max can help Ultra make it through the next
six hours even if Max is behind its own weekly pace. Moves work both ways,
but Pace keeps a reserve for other Ultra users. When a weekly or five-hour
limit resets in less than an hour, each affected chat stops once so it can
reuse its account after reset. Resending switches to the available plan.
For a longer five-hour wait, the chat continues automatically if the other
plan is ready and preferred. Pace judges that from the five-hour limit, both
resets, the balances and expected use. It doesn't depend on the plan names.
New chats also avoid Max while its five-hour limit is behind pace, if Ultra
can cover the work until that limit resets.
See [CLIProxy](agents.md#cliproxy) for the thresholds and exceptions.

Pace counts a chat as active after two successful calls in 20 minutes,
including one in the last five. It estimates their share of the last hour's
quota use from token counts. Extra demand above the usual hourly rate fades
to zero over the next hour. For Codex this affects only the forecast.

Run `sudo -Hu cliproxy host-tools cliproxy insights` on Predator for decision
history, forecast errors in weekly points and session changes.
The private daily logs keep hashed account and session identifiers, routing
reasons, model, status, sizes and token counts for up to 28 days. They omit
prompts, responses and credentials. A change in cache writes between turns
is an estimate, not the measured quota cost of moving a chat.

`replay.recordedLoad` compares policies on the longest continuous set of
ten-minute readings. Each policy learns from its own preceding simulated
balances and forecast errors. It keeps estimated background usage on its original
account and divides your usage among calls in each interval. Without call
metadata it simulates new chats only. `--calls file.json` accepts a JSON
array of `[unixSeconds, numericSessionId, requestBytes, cacheReadTokens]`
for a combined trace. `lastDayScenarios` needs a full day and assumes
12% Ultra and 30% Max left, varying Max's five-hour cost from 10 to 20
points per weekly point. `earlySeconds` measures time without Ultra before
its final 15 minutes. `emptyBeforeResetSeconds` reports how long each newly depleted
plan was empty before reset, in Ultra, Max order. `cacheReadsAtRisk` counts reads on simulated moves, not lost
tokens. The simulation never writes live routing state.

The Claude Platform grant is separate. In Predator mode `pace-grant.timer`
syncs the latest promotional balance from both workstations.
Pace includes the balance in its report for up to six hours. The turn count
divides unreserved credit by the $2 reserve for an Opus turn. The daily
target shows how much available credit to use each day before expiry.
After six hours of balance readings, hover over it to see how much credit
would expire at the current rate. Pace uses up to seven days of readings.

For turns on promotional models, OpenCode reserves a fixed amount per model
on Predator before sending the request directly to Anthropic: $2 for Opus,
$1 for Sonnet and $0.05 for Haiku. Both machines see the same available
balance, so a turn starts on the grant only while its reserve fits. A
completed turn counts at its actual cost until the next balance reading. Abandoned reservations expire
after three hours. If a reservation fails, OpenCode uses the matching
Claude subscription model.

OpenCode and Pace use the same Claude Console reader. It counts only the
unexpired subscription promotion that expires first. Purchased credits never
count. It stops if the session has access to multiple API organizations.
To renew an expired session, update `anthropic_console_session` in
`secrets/services.yaml` with the `sessionKey` value from `platform.claude.com`
using SOPS, then activate Home Manager on both workstations. The session
stays on the workstations. Check the local balance and Predator's report:

```sh
host-tools cliproxy grant-balance
host-tools cliproxy pace
```

## Blood Hex voice dictation

Main and laptop run Blood Hex, the Hex 4 beta. `pkgs/blood-hex` builds it
from upstream's `blood` branch with
Vulkan, because the official Linux build recognizes speech on the CPU only.
Every main or laptop deploy moves it to the newest published beta through
`host-tools update-blood-hex`, which writes the release's commit and matching
toolchain to `pkgs/blood-hex/pins.json`. Upstream doesn't publish a beta's commit,
so it takes the newest one on the branch at release time.

`hex-microphone.patch` adds Hex Microphone, an input that call apps can select. It
carries the microphone, and silence while you dictate. While its Labs toggle is on,
Hex keeps the microphone open and follows a new default input only once it reopens
it, for example after a restart. An update that does not build with the patch is held
back: rebase the patch, or drop it once upstream has the feature.

On first start, `blood-hex.service` imports Hex 3's settings and history into
`~/.blood-hex` and selects the Cohere model already in `~/.local/share/hex`.

Chezmoi tracks two files in `~/.config/hex`. `portable-settings.json`, the Hex
bundle described below, supplies shortcuts, vocabulary and replacements, because
T3 reads its dictionary there. `blood-settings.json` holds the other shared
settings and wins over the converted values.

- `chezmoi re-add` runs `blood-hex-settings capture`, which saves edits made in the
  app. Vocabulary and replacements go to the Hex bundle. Words it cannot
  represent stay local, with a warning. A setting that was never shared also
  stays local, because Chezmoi pushes what it saves: add it to
  `blood-settings.json` once to share it.
- `chezmoi apply` and `update` run `blood-hex-settings sync`. It merges bundle
  changes and restarts the app, after waiting up to a minute for a dictation,
  meeting or screen capture to end. If it stays busy, the changes apply when the
  service next starts.

Conflicts resolve as described in [Settings edited on two
computers](#settings-edited-on-two-computers). If syncing fails, the service
warns in the journal and starts with the local settings.
`~/.blood-hex/shared-settings.json` keeps the last shared values, and
`replaced-settings.json` next to it the values that the last sync replaced. Each
machine keeps its own history, recordings, meetings folder, model path and
compute device.

Meta+Escape cancels a dictation: `cancel_hotkey` is `custom:tap:cmd+Key53`, because
the app has no name for Escape and cannot record it.

Its Wayland shortcuts need the `input` group, which lets every program of that
user read all keystrokes: `sudo usermod -aG input "$USER"`, then reboot. Pasting
asks once for remote control permission. To go back to Hex 3, disable
`workstation.bloodHex.enable` in the shared module, update the host assertion and
activate; its settings and history are untouched.

## Settings edited on two computers

T3, Hex, Blood Hex and Pear settings merge without asking. Edits to different
settings combine, and so do vocabulary entries, replacements and T3 projects.
When both computers changed the same setting:

- `chezmoi apply` and `update` take the shared value, print the setting's name and
  back up the local one.
- `chezmoi re-add` saves this computer's value. It first applies files that only
  the repository changed, so it cannot save their old content. If the other
  computer pushed first, `scripts/chezmoi-git` rebases and pushes again.
  `.gitattributes` makes Git combine the files with `host-tools merge-settings`,
  and the later save wins.
- Every `re-add` updates all the portable files, even if you name only one. If the
  repository then changes an unsaved one, the next `re-add` merges both, using
  the copy in `~/.local/state/settings-bundles`. In that state `chezmoi update`
  asks about the file; skip it and run a full `chezmoi re-add` first, because
  "overwrite" also reverts the unsaved edit in the app.

T3 still stops when its record of the last sync is unreadable, because nothing
then tells the two sides' edits apart.

## Hex 3 and shared preferences

`modules/home/workstation/hex.nix` starts Hex 3 with the graphical session on
hosts with Blood Hex disabled.
Home Manager owns `hex.service` and a hidden XDG autostart entry so the app's
Launch at login toggle cannot create a second login launcher. `hex-model.service`
installs the selected model if needed. Nix compiles Hex from the upstream `dev`
branch with upstream's own `nix/package.nix`, through the `hex` flake input,
including matching Mesa Vulkan drivers. The CLI and desktop
launcher use that same Nix package. `nix flake update` advances the input;
activate Home Manager after updating it to install a newer commit, then
restart `hex.service` after activation to use the new build immediately. Hex
does not replace the Nix-owned executable itself.

Chezmoi tracks `~/.config/hex/portable-settings.json`, captured from the current
preferences with `hex-settings capture`. The bundle selects Cohere Transcribe,
English transcription and UI, Meta+Space dictation, Ctrl+Alt+V paste-last,
toggle recording, the current Labs switches and five-minute idle unloading.

T3 uses Cohere Transcribe too. Cohere can't use vocabulary hints during
recognition; Hex applies Global replacements after transcription. `t3-settings
sync` imports both the vocabulary and Global replacements from the Hex bundle
into T3's dictionary. Keep aliases
specific: `new shell output` can map to `Nushell output` without changing
`open a new shell`.

The allowlist in `pkgs/host-tools/src/hex-settings-allowlist.json` includes
shortcuts, output modes, rewrite prompts and vocabulary. Review personal text
in those preferences before saving it to Git.

Microphone names, local folders, keyboard input-source IDs, model recents,
calendar identifiers, capture routing and migration state stay on each device.
Credentials, portal tokens, recordings, history and model downloads never enter
the bundle. Do not add `~/.local/share/hex` to chezmoi.

`chezmoi re-add` captures preferences before saving the portable file. Apply
merges bundle changes without replacing private fields; Hex reloads the file
while idle. Local-only edits remain untouched until capture. The helper keeps a
baseline and the last overwritten settings file, mode 0600, under
`~/.local/state/hex-settings`. It has no background watcher.

```sh
chezmoi re-add ~/.config/hex/portable-settings.json
hex-settings sync --dry-run
```

Chezmoi auto-commits and pushes; review unrelated staged changes before re-add.
On a new workstation, apply the portable file and chezmoi hook configuration,
then activate Home Manager. Portal approvals and microphone selection remain
device-local.

## Pear Desktop

Pear Desktop (YouTube Music, `pear-desktop-bin` from the AUR) keeps settings,
window state and plugin credentials in `~/.config/YouTube Music/config.json`.
Chezmoi tracks `~/.config/pear-desktop/portable-settings.json`, and
`pear-settings` syncs it through the engine Hex also uses,
`pkgs/host-tools/src/portable_settings.rs`. The allowlist in
`pkgs/host-tools/src/pear-settings-allowlist.json` admits app options and
plugin preferences, including every on/off switch Pear has stored; a plugin
never toggled keeps each machine's default. Window geometry, the last URL, the
saved volume, themes, the proxy, hardware acceleration, download folders,
output devices, picture-in-picture state, API server secrets and scrobbler
tokens stay on each device.

The hooks match Hex: `re-add` captures, `apply` and `update` sync without
capturing. Pear rereads the file on every access, so sync works while it runs; plugin switches take effect after a restart. Keep
Override user agent off: it reports Chrome 130 on a newer engine, and YouTube
then stops streams after about 40 seconds
([pear-desktop#4799](https://github.com/pear-devs/pear-desktop/issues/4799)).

```sh
chezmoi re-add ~/.config/pear-desktop/portable-settings.json
pear-settings sync --dry-run
```

## Workstation memory

Main and laptop share `arch/maintenance/zram-generator.conf` and
`arch/maintenance/99-swappiness.conf`. They set zstd zram to twice physical RAM
in logical capacity, with priority 100, swappiness 150 and watermark scale 125.
Zram allocates physical RAM as needed; the logical limit does not reserve that
amount. Predator keeps its existing server defaults.

The same sysctl file reserves 256 MiB of free RAM and turns on background
compaction. Without them, a USB transfer to a phone could find no free 16 KiB
block and make the kernel kill a build while plenty of memory was reclaimable.

`arch/maintenance/thp-defrag.conf` sets transparent huge-page `defrag` to
`madvise`. The kernel default let failed huge-page requests from Rust builds wake
`kswapd`, which evicted cached files that then had to be read from the SSD again.
The file holds the measurements and how to undo it.

`sudo "$(command -v host-tools)" arch-maintenance` installs all three into `/etc`.
Sysctl and huge-page changes apply immediately. Reboot to apply a changed zram
capacity; resetting an active device would require moving its swapped pages
elsewhere.
Files under `dotfiles/system/main/` are captured system backups, not the policy
source.

`/tmp` is a tmpfs, so files left there use RAM and zram.
`modules/home/workstation/agent-tmp.nix` deletes anything unused for three days.

Jobs that agents start with `systemd-run --user` stop after three days unless the
caller sets `RuntimeMaxSec` or names a slice
(`modules/home/workstation/background-jobs.nix`).

## Agent database storage

On main and laptop, `~/.t3/userdata`, `~/.local/share/opencode` and
`~/.local/share/sleev` carry the Btrfs No_COW flag (`chattr +C`). Their SQLite
databases rewrite small pages constantly; with copy-on-write they had split into
up to 2.7 million extents, and a T3-like test load wrote 481 MB instead of
195 MB. The cost is that Btrfs neither checksums nor compresses these files.

`modules/home/workstation/database-nocow.nix` creates the folders and sets the
flag before Home Manager installs or starts the apps, so databases on a new
install get it from the start. Other filesystems are left alone. The flag only
affects files created afterwards: for a database that already existed, each
switch prints a warning until it is converted. Stop every app that has it open
and check that no `-wal` file is left. That file can hold committed data: never
delete it, run `pragma wal_checkpoint(truncate)` on the database instead. Copy
the database to a new file in the same folder with `cp --reflink=never`, compare
the two with `cmp` and swap them. Check the result with `lsattr`.

## Workstation build memory

`workstation-oom-protect.service` runs the root-owned `host-tools oom-protect`
process policy on the desktops. Every 250 ms it sets `oom_score_adj=-900` for
mirsella's Rio and WezTerm executables. They remain eligible for kernel
OOM killing, but are strongly deprioritized. Agent servers such as OpenCode and
T3 keep the default score. Compilers and WASM build tools get
`+800`; Cargo gets `+500`. The kernel considers memory usage along with these
adjustments, so they express a preference rather than a strict kill order.
While it runs, the policy publishes `300` in `/run/oom-protect/long-build-score`.
A build that takes hours to redo reads that file, sets the score on itself before
starting its tools, and the policy leaves it on its compilers, so another
session's short check is killed before a release's link step. Without the file
such a build changes nothing, so it behaves the same on hosts without the policy.
The policy uses executable names, so changing a thread's name does not change
its priority. Newly started processes receive the policy on the next scan.
A process that refuses the change, such as an anti-cheat game, keeps its score
and is logged once; the policy carries on with the others. The service never
hits a start limit: failed restarts back off to five minutes and keep trying.

Linux inherits OOM scores across fork and exec. The policy resets inherited
`-900` scores to `+200` when a child runs another executable, so browsers,
shells and build scripts do not retain their parent's protection. This reserves
`-900` for the listed interactive executables within this user's processes.
Home Manager sets `OOMPolicy=continue` on every desktop application, so an
OOM-killed tab or child process does not close the rest of the app. Rio and
WezTerm also get `ManagedOOMPreference=avoid`: oomd prefers other cgroups if
monitoring is enabled.

Zen is the exception and keeps `OOMPolicy=stop`: its main process holds the GPU
buffers, so a leak there is only freed when the whole browser closes. A memory
limit on its unit would not help, because the kernel does not count GPU buffers
against it.

One such leak comes from calls. While Zen's audio output is stalled, Firefox keeps
every video frame it receives, with no limit
([bug 2112655](https://bugzilla.mozilla.org/show_bug.cgi?id=2112655)): a 720p test
call added about 45 MiB of graphics memory a second. A failed Bluetooth headset
can stall it for good, because WirePlumber suspends the output but leaves streams
linked to it. `skip-failed-output.lua` moves them to the next output and tries the
failed one again after seven seconds.

`headset-fallback.lua` keeps that move private, also when a headset is switched
off: sound goes to another headset if one is connected, otherwise to the next
output, muted. It unmutes that output two seconds after the headset is back or
you choose the output yourself. Unmuting it by hand works too. If its volume
changed while it was muted, a WirePlumber restart before then leaves it muted.
Virtual outputs without a device cannot be muted, which is logged.

On Arch, the maintenance installer installs the policy. To install just this
service, without running storage maintenance:

```sh
sudo "$(command -v host-tools)" arch-maintenance --oom-only
```

Apply the Home Manager profile for the user-service drop-ins.

Cargo starts every program it built through `~/.local/bin/cargo-runner`, set as
`runner` in Cargo's `config.toml` on main and laptop. It lets each test and
benchmark program map as much private memory as the machine has RAM. One that
asks for more fails with `memory allocation of N bytes failed`; with
`--no-fail-fast`, Cargo still runs the other test programs. On Dec 26, one test
asked for 64 GiB and filled main's RAM and swap. `cargo run` and doctests have
no limit. To run a test without it, such as one built with a sanitizer, set
`CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER=env`.

Main's `/etc` also sets oomd's `SwapUsedLimit=95%`, backed up under
`dotfiles/system/main/` by `dotfiles/update-system-backup.sh`. The threshold is
dormant because no cgroups are opted into oomd monitoring.

## Marshall Acton II

LU ACTON 2 can stay connected to [two audio devices at a time](https://www.marshall.com/us/en/support/speakers/support-for-acton-ii-bluetooth/how-to-connect-and-pair).
A phone playing through headphones can still hold a speaker connection. A third
device may show "Connected" over Bluetooth LE while its audio connection times
out. Disconnect the speaker on one of the other devices, then click **Reconnect**
in the KDE notification. There is no need to unpair it.

On main and laptop, `bluetooth-volume.service` tries to restore missing audio
once per connection. If no audio output appears, it waits for a click before
trying again. It also restores missing volume control. After a successful
request it limits the speaker to 40% once, when this computer is playing.
An idle computer leaves the other source's volume alone. Starting playback on
another connected device can switch the speaker to that device.

## Android wireless debugging

`adb-wireless.service` starts at login on the workstations. It subscribes to ADB's
device-change notifications and reconnects each configured phone (`188b31ee` on
every workstation, plus the FP3 `A20AAFYS0202` on the laptop) using its current
IP and port from mDNS. While connected it re-checks mDNS every five seconds and
reads the device socket's local payload counters every minute, but otherwise
waits without running anything else. A disconnect wakes it immediately; while
disconnected it retries discovery every two seconds through ADB's local server at
`127.0.0.1:5037`.
ADB's native auto-connect handles new announcements. The service starts the server
if it exits and logs state changes and connection errors to the user journal.
It waits up to 90 seconds for a default route before starting: the ADB server
binds its mDNS responder to the interfaces that exist when it starts, so a login
that beats the Wi-Fi lease would otherwise leave discovery dead until restart.
That server also serves USB phones and every other ADB client, so stopping or
restarting the unit ends only the watcher (`KillMode=process`). To restart the
server itself, run `adb kill-server`; the watcher starts a new one.
ADB enables `SO_KEEPALIVE` with a one-second idle and probe interval on each
device socket, so each connected phone is woken once a second while a transport
is open. The watcher holds that connection only while it is wanted. It drops a
transport once its phone has stopped advertising for fifteen seconds and has
stopped acknowledging those probes (`lastack` in `ss`). Discovery alone is not
enough: multicast between Wi-Fi clients is unreliable, and the laptop's ADB
server loses a phone that main still sees for minutes to hours. A transport
kept without an advertisement is logged as such. Only mDNS gives a transport's
address, so the watcher notes each one it holds in
`$XDG_RUNTIME_DIR/adb-watch/<serial>`. A restarted watcher takes that transport
up again if the phone is unadvertised but still answers there. A connected,
unadvertised phone with no such note is logged as unwatched until it advertises
again.

A phone that advertises nothing and has no transport is dialled at the noted
address: first when the fifteen seconds end, then after one minute, doubling up
to every 15 minutes. That reconnects a phone whose connection dropped while it
stayed on Wi-Fi, such as after the workstation resumes from suspend, without
waiting for discovery. It cannot reach a phone that rejoined Wi-Fi or had
Wireless debugging toggled, because either one moves the port; only a new
advertisement gives the new one. A transport dialled this way is named after
its address, and the watcher drops it for the advertised name once ADB's
auto-connect adds that. After this host turns Wireless debugging off, the note
is removed and nothing is dialled.

The workstations share the phone's idle shutdown. When a sample shows payload
traffic, the watcher updates `/data/local/tmp/adb-wireless/<hostname>` on the
phone, at most every 30 minutes while the phone stays in use, and leaves that
write out of its own accounting. Keepalive probes carry no payload, so they never
count as use; the counters come from `ss`, which is why the unit's PATH carries
`iproute2`.

Android build tools (Gradle's Android plugin, Android Studio, Flutter) read the
property list of every phone the ADB server lists, including phones a build does
not target, so builds for a USB phone used to keep Wireless debugging on
indefinitely. Each marker command also prints the size of `getprop`'s output. A
sample in which the workstation sent at most 512 bytes per read and received
one to four property lists, each within 2% of that size, is logged as a
build-tool read and is not use. Everything else still counts, and so does every
change until the phone has reported a list of at least 16 KB. A sample that
finds the socket moving is read again a second later, so a read in flight is
not split in two.

Once a watcher has seen no traffic for three hours
(`services.adb-wireless.idleMinutes`), it reads all workstations' marker ages on
the phone's clock. Its own marker also recovers the idle history after a daemon
restart or workstation reboot, without starting another three-hour window.
Reconnecting only resets the socket counters, not the idle deadline, and suspend
counts toward the deadline. A marker younger than the limit plus those 30 minutes
keeps Wireless debugging on until it ages out; otherwise the watcher records the
closing listener and runs
`settings put global adb_wifi_enabled 0`, which turns Wireless debugging off
and ends every connection. A host that is offline or whose watcher stopped
simply leaves its marker ageing. Use from a host whose watcher is not running is
not recorded. Shutdown comes three to four hours after the last use from any
workstation. An empty history starts and records a new idle window. After an
automatic shutdown, a new Android listener retires the previous session's markers,
including any another watcher wrote during shutdown. An ordinary port change or
TCP reconnect without a closing session preserves history. Manually toggling
debugging without an automatic shutdown also preserves the previous idle history.
While all hosts are idle the phone sees only one marker read at startup and at
each deadline. If the
markers cannot be read or the shutdown fails,
Wireless debugging stays on and the watcher asks again after 15 minutes.
Enabling Wireless debugging again on the phone itself, from a Quick Settings tile
or Developer options, makes it advertise and the watchers reconnect within
seconds.

Each marker contains JSON with the latest detected activity: the watched serial
and IP:port, detection time on the workstation, sampling interval, and previous,
current and delta TCP byte counters, including retransmissions. It also records
the publication time on the phone, so a delayed marker write is distinguishable
from new traffic. The reason is `payload_changed`, `counters_decreased`,
`unknown_baseline` or `new_session` (initialization, not detected traffic). The
journal logs each detected change, each discounted build-tool read and each
successful marker publication. Only the
watched device's socket counts; USB phones and local connections to the shared
ADB server do not.

These counters cannot identify a shell command, an app or intentional use, so
`command` is explicitly `null`. This is a traffic trace, not a command audit.
Markers replace the previous record rather than growing indefinitely; the
journal retains earlier detections. Marker modification times still coordinate
shutdown, and tracing adds no phone polling or extra marker writes. Reading a
marker with `adb shell cat` is itself ADB activity.

It uses Android Studio's SDK at `~/.local/share/android/sdk/platform-tools/adb`.
Pair each workstation once through Android's **Wireless debugging → Pair device
with pairing code**, then run `adb pair IP:PAIRING_PORT`. Keep Wireless debugging
enabled and the phone on a LAN where mDNS reaches the workstation. If Android
turns Wireless debugging off, enable it again on the phone. The service cannot
turn it on remotely after losing ADB access.

After applying Home Manager on Arch, start the service for the current login:

```sh
systemctl --user start adb-wireless.service
journalctl --user -u adb-wireless.service -f
adb devices -l
```

`adb-status` (`host-tools adb-status`, linked into `~/.local/bin` by Home
Manager) prints what the watcher last saw of each phone: its
connection, the earliest time Wireless debugging can turn off, the last use
this host counted, the newest use recorded on the phone by any workstation and
the build-tool reads it ignored. It reads the status files the watcher keeps in
`$XDG_RUNTIME_DIR/adb-watch/<serial>.json` and never contacts the phone;
`--json` prints them as they are. The shutdown time is a lower bound: it comes
from the markers this watcher has read, and another workstation's later use
moves it without this host knowing until its own deadline.

Stop `adb-wireless.service` before intentionally disconnecting a watched phone,
otherwise it reconnects when ADB reports the disconnect. Watched serials default
in `modules/home/workstation/adb-wireless.nix`; a host adds phones it is paired with, as the
laptop does for the FP3.

## Laptop RyzenAdj recovery

`ryzenadj-laptop` maintains the laptop's existing limits on AC power in performance
mode. Each application selects `ryzenadj --max-performance` first, then writes the
custom power and temperature limits. This applies on startup, entry into AC
performance mode, readback drift and recovery retries, including after a profile
cycle. Limits are only written on AC power, so the last applied values stay in
place on battery until another platform profile reprograms them.

It samples every five seconds. A sample is suspicious only when the CPU is busy
(at least 60%, excluding I/O wait) while package power is at most 17 W and mean
CPU frequency is at most 1.8 GHz; an idle machine fails the busy check, so low
clocks and low power alone never start recovery. A core at or above 85 °C is
treated as thermal throttling rather than a stuck cap. Two consecutive suspicious
samples reapply RyzenAdj, and three reapply attempts five seconds apart are
followed by one balanced-to-performance cycle when the condition persists and the
ten-minute cooldown allows it.

Recovery requires a core temperature below 85°C and an APU skin reading below
50°C. CPU use excludes I/O wait; memory pressure does not veto recovery when the
CPUs are still busy. These checks are a heuristic for the observed low-power state,
not proof of a firmware fault. Recovery does not disable thermal protection or
raise the configured limits.

Profile cycles have a ten-minute cooldown, saved in the service's state directory
so restarting the service cannot bypass it. Once the recovery commands finish,
the watcher observes for up to three minutes. Five seconds at or above 20 W counts
as recovery even if CPU use falls; high clocks alone count only while CPU use is
at least 60%. An unsuccessful or inconclusive attempt does not disable monitoring
or future recovery. Another sustained low-power episode can trigger an attempt
after the cooldown expires. If the charger or selected profile changes during
recovery, the watcher aborts rather than forcing performance mode.
If returning from balanced to performance fails, it retries that step every five
seconds while the charger and profile checks still permit it.

Read recovery decisions with `journalctl --user -u ryzenadj-laptop`. While a busy CPU is stuck at low power
and clocks, the watcher logs temperatures, recovery state and remaining cooldown
at most once per minute, even when recovery is blocked. Episode start and sustained
recovery are logged separately from command completion, including delayed recovery
after the verification window. These observations do not prove the commands caused
the recovery.

## Arch maintenance

`arch/maintenance/` holds the root-owned maintenance for both workstations:

```sh
sudo "$(command -v host-tools)" arch-maintenance
```

On the Arch Btrfs workstations, `/nix` and `/var/lib/docker` mount from separate
`@nix` and `@docker` subvolumes, keeping their churn out of Timeshift root snapshots.

The installer preserves machine-specific Nix and Timeshift settings. It schedules
daily Nix GC with 7-day generation retention, two weekly and one monthly
Timeshift snapshot plus two pre-upgrade snapshots, a 1 GiB journal cap, old Docker
builder cache pruning, and a daily Btrfs space check. When `fail2ban` is installed, the
installer also enables its SSH jail: three failed logins ban an address for a
minute, then five, ten, twenty minutes for repeat offenders, doubling up to a
week, and the LAN is trusted. Arch
uses btrfs-progs' monthly scrub timer and its own space-check unit. Home
Manager turns on the kernel's dynamic data reclaim for every mounted Btrfs
(`/etc/tmpfiles.d/btrfs-reclaim.conf`). Once unallocated space falls below about
ten data chunks, it compacts a block group when a deletion leaves it mostly
empty, so no scheduled balance runs. `btrfs-periodic-reclaim.service` switches
to periodic reclaim from Linux 7.5, which fixes a bug that kept it from running.
Each host caps the kache build cache with `workstation.kache.maxSize`: 300 GiB
on main and 200 GiB on the laptop (see `pkgs/kache/README.md`).
Predator uses the equivalent Nix GC, journal and fail2ban settings from
`modules/nixos/common.nix`.

On Arch, `modules/home/arch/package-cache.nix` configures the native weekly
`paccache.timer` to keep the newest cached version of each package. Home Manager
activation requires `pacman-contrib` and passwordless sudo to install its root
service drop-in and enable the timer on main and laptop. It does not uninstall
packages or prune Paru's build directories. Run `sudo systemctl start
paccache.service` to clean the cache immediately; older cached versions will no
longer be available for offline downgrades.

On Arch, Home Manager also prunes the user's Nix profiles daily with the same
7-day retention; the root timer cannot prune profiles in the user's XDG state
directory. Active profiles and their dependencies stay rooted, including main's
GGUF model. Builds can also trigger GC below 10 GiB free, targeting 20 GiB free.
