# Agents

## OpenCode, Codex, Claude Code and T3 Code

The workstations set `programs.agent-tools.enable` in
`modules/home/workstation/default.nix`, and Home Manager runs the Nix-built
`bootstrap-agent-tools` helper during activation. Predator installs none of
these agents; its Hermes runs its own Nix Claude Code. The helper seeds missing
official standalone installs: the latest OpenCode v2 and stable Codex CLIs,
Claude Code CLI (pinned seed), and the latest T3 nightly CLI and desktop AppImage.
Existing installs are left untouched. To apply just this bootstrap
without switching the rest of a host's configuration:

```sh
mkdir -p ~/.local/state/agent-tools
nix build .#agent-tools --out-link ~/.local/state/agent-tools/bootstrap
~/.local/state/agent-tools/bootstrap/bin/bootstrap-agent-tools
```

Bootstrap registers
`~/.local/state/agent-tools/installed` as a Nix GC root. The desktop launchers and
service drop-in use that stable path. Rebuilding or removing the build out-link
does not unprotect the installed package. Bootstrap updates the installed root
only after the native installs succeed; it does not retain old package roots.

Nix builds the Rust helpers and caches package outputs. Cargo compilation
directories are temporary, not part of the installed package. For interactive
Cargo work, use the crate's ignored `pkgs/<crate>/target/` directory.

OpenCode lives at `~/.opencode/bin/opencode`, linked from `~/.local/bin`.
Codex lives under `~/.codex/packages/standalone`, and T3's CLI releases under
`~/.t3/runtime/versions`. Claude Code uses Anthropic's native layout:
`~/.local/bin/claude` links into `~/.local/share/claude/versions`. The desktop
AppImage is a writable file at
`~/.local/share/t3code/app/T3-Code-nightly.AppImage`. OpenCode, Codex and T3
download from their official sources only on first install. Bootstrap leaves
existing launchers, runtimes, the T3 service and the AppImage alone. If a launcher is
broken or missing from an existing install, repair it manually. `opencode upgrade`,
`codex update`, `claude update`, `t3 update`,
and the desktop's updater own subsequent releases.
Claude Code also auto-updates in the background, and T3's Claude provider runs
`claude update` itself.

Chezmoi configures Codex's built-in OpenAI provider to use the local Sleev
gateway. For standalone Claude Code, it merges
[Sleev's HTTPS proxy settings](https://sleev.ai/docs/harness-setup/claude-code)
into `~/.claude/settings.json` once the gateway creates its CA and shell
prefix. If you already ran Chezmoi before starting the gateway, rerun
`chezmoi apply --parent-dirs ~/.claude/settings.json` after it starts.
Restart any running Claude Code sessions to pick up the settings.

Nix supplies the `t3code`/`t3code-nightly` launchers and desktop menu entry,
which run the AppImage directly. A service
drop-in puts `~/.local/bin` first in T3's PATH while preserving existing shell
exports without overriding T3's temporary directory. It adds
`~/.nix-profile/bin` if missing, after native tools. Bootstrap installers use their default temporary directories.
T3 owns its background-service unit and updater state. Bootstrap sets up the
service on a fresh CLI install if the user manager is available; otherwise run
`t3 service install` to set it up later. `t3 update` repoints T3's tracked CLI
launchers. For a noninteractive update, run `t3 update --yes` outside the T3
service, for example in an SSH shell, to allow it to restart the server.
If the CLI changed versions but the old server is still running, run
`~/.local/bin/t3 service restart`. Desktop-app updates do not update
`~/.local/bin/t3`. `t3-settings`
runs the running server's own runtime CLI, so a stale launcher does not break
capture or sync. Home Manager runs no settings watcher and no CLI-alignment
unit.

T3 has no always-on setting. Each server records when T3 Connect can reach it
and counts the machine as always on after 22 hours up on two of the last three
days. Clients expect a machine that falls short to be offline at times, and load
balancing picks it last. `host-tools t3-always-on` shows the verdict for main
and laptop; `--reset` deletes the record on both without restarting T3. Clients
that are already connected keep the old verdict until they reconnect. The
verdict stays undecided for two to three days and returns to "not always on" if
the machine still sleeps or loses its T3 Connect tunnel. Clients treat undecided
as always on, but T3 downloads updates in the background only on a machine it
has confirmed as always on.

Chezmoi stores portable T3 preferences and project registrations in
`~/.config/t3code/portable-settings.json`. The Nix-built `t3-settings` helper
captures fields listed in `pkgs/host-tools/src/t3-settings-allowlist.json`.
It excludes credentials, provider environment variables, browser profiles,
saved connections, microphone devices, extra tracked project folders,
onboarding state, window geometry and load-balancing weights, because each
workstation sets itself to Normal and the other one to Prefer. Raw `~/.t3` and
Electron profile directories are ignored by chezmoi. Conversations and
attachments need a separate backup.
T3 launches its own OpenCode server for providers without `serverUrl`.
The drop-in installed by `bootstrap-agent-tools` sets their `OPENCODE_CONFIG`
to the packaged config before every T3 service start. It hides native
scheduling, delegation, and session/worktree tools in T3. Standalone OpenCode
keeps those tools and owns the shared queue. Use a separate provider instance
for external servers. After manually running bootstrap, run
`systemctl --user daemon-reload`. The first activation needs a full T3 service
restart when work is idle; an in-app update alone does not run the hook.
Once applied, the provider setting persists across updates. A provider with a
custom `OPENCODE_CONFIG` keeps it, and legacy settings must first be migrated by T3.
The shared standalone service on port 14096 was retired. If an instance uses a
local service, sync reads its password from `~/.config/opencode/service.json`
into local T3 settings; the next `chezmoi apply` refreshes it after rotation.
The password stays out of portable captures and Git.
Other endpoints keep their own credentials. GitHub device authorization and
agent-provider logins remain device-local.
Capture and apply report unknown field paths without printing their values.
Add a field to the allowlist to capture it, or set its rule to `false` to
explicitly ignore it. Known exclusions do not produce warnings.
`localProjects` in the allowlist names projects that belong to one machine:
capture leaves them out of the bundle, and they stay registered where they are.
`usageModelFilter` hides OpenCode's `claude-agent` models from T3's usage page:
the Claude Code logs already count those requests, with exact versions. Add any
new `claude-agent` model to it.
A managed client or server key that the running T3 version's server binary
and client assets never mention is retired. Capture leaves it out of the
bundle, apply deletes it from live settings, and both warn so the entry can be
removed from the allowlist.
When a repository update adds new portable fields, rebuild the `t3-settings`
helper before running `chezmoi apply` with the updated bundle.

Capture writes a version 2 snapshot of all allowlisted persisted values,
including explicit `false` and `null`. Apply resets omitted managed keys to
the destination T3 server's defaults. This also syncs switches that T3 turns
off by deleting their saved value, rather than leaving an older machine's
enabled setting untouched. Unknown fields and device-local exclusions stay
intact. Keybindings and other lists are replaced in full.

Snapshots do not need a desktop AppImage or extracted defaults, so capture and
sync work without a desktop session and while the desktop and server versions differ.
The helper still requires its runtime CLI to match the running server.
Only version 2 snapshots are accepted; recapture an older bundle with
`t3-settings capture`.

Preferences changed in the app are captured into the portable bundle when
`chezmoi re-add` runs. Repository changes reach T3 when `chezmoi apply` (or
`chezmoi update`) runs its post-hook: `t3-settings sync --if-running
--no-capture` applies bundle changes but never writes live-only changes back
into the chezmoi-managed bundle. When both sides changed, sync [merges
them](workstation.md#settings-edited-on-two-computers). It stops only when its
record of the last sync is unreadable: choose with `t3-settings sync
--force-capture` (live wins) or `--force-apply` (bundle wins), and run
`chezmoi re-add` after a live-wins capture. The hook skips when no T3 server is
running and passes `--dry-run` when chezmoi is previewing. There is no background watcher. Every overwrite, adoption, merge and
conflict is archived with before/after snapshots under
`~/.local/state/agent-tools/t3-settings-history/` for recovery. If apply reports
live-only changes, run `re-add` to save them.

To capture and commit the bundle to Git:

```sh
chezmoi re-add ~/.config/t3code/portable-settings.json
git diff -- dotfiles/private_dot_config/t3code/private_portable-settings.json
```

The `re-add` pre-hook runs `t3-settings capture --if-running` to refresh the
local portable bundle before chezmoi copies it into the source. Captures
attempted with no live T3 server skip with a diagnostic; capture errors stop
`re-add`. Its post-hook records the sync baseline only when the source copy
matches the captured bundle. A dry run, failed re-add, or re-add of an unrelated
file does not acknowledge settings that were never saved into the repository.
The hook also runs for targeted and dry-run invocations: it refreshes the local
bundle, while chezmoi controls which files are saved. To save only T3 settings,
use `chezmoi re-add ~/.config/t3code/portable-settings.json`.
The `apply` and `update` post-hooks run
`t3-settings sync --if-running --no-capture` after chezmoi writes managed files,
so a normal `chezmoi apply` or `chezmoi update`
applies repository changes without modifying the portable bundle. Live-only
changes are reported and left for `chezmoi re-add`. Chezmoi's usual automatic
commit and push apply.
Review other repository changes before `re-add`; automatic commits can include
unrelated staged changes, and the captured bundle includes project script
commands and URLs. On each receiving machine, `chezmoi update` must first pull
the repository successfully; Git combines only the settings bundles for you, not
other conflicting files. `chezmoi update --apply=false` only pulls and does not
sync settings.
Do not `chezmoi add` the live T3 settings files.

Completed migration backups under `~/dev/opencode-v1-backups` can be enrolled
with `host-tools agent-tools-backups enroll <bundle-directory>`. The weekly
Home Manager timer keeps the newest two enrolled bundles and every enrolled
bundle younger than 30 days. It prunes complete bundle directories together;
unenrolled directories and symlinks are excluded. Preview retention with
`host-tools agent-tools-backups prune --dry-run`.

`t3-settings capture` can refresh the local bundle separately without committing
or pushing. Home Manager installs its launcher at `~/.local/bin/t3-settings`.
Before the next activation, build the bootstrap package above and create the
same launcher link if it is absent:

```sh
ln -s ~/.local/state/agent-tools/installed/bin/t3-settings ~/.local/bin/t3-settings
```

Run `chezmoi init` to regenerate the hooks in `~/.config/chezmoi/chezmoi.toml`
on an existing machine. That config is generated from the source template, not
managed as a normal destination file.

On another machine, clone the project checkouts, start the T3 server, then:

```sh
chezmoi apply ~/.config/t3code/portable-settings.json
t3-settings apply --dry-run
t3-settings apply
```

Apply merges allowed fields and preserves local credentials and unlisted
settings outside lists. List settings, including keybindings, favorites,
model options and project scripts, are replaced in full; unknown fields
inside their items are not preserved. Version 2 snapshots reset omitted managed
preferences to T3 defaults. Project paths under the source user's home become
`~/...`; registration uses T3's
project API and maps overrides to the destination IDs. Project settings use
T3's canonical overrides; derived legacy views stay local. Missing checkouts
are skipped with a warning; clone them and apply again. Existing conversations and
projects outside the bundle are preserved. Saved server exposure and local
environment preferences apply too. Close the settings editor while restoring,
then restart the desktop to reload client preferences. Neither command clones
repositories or restores authentication. Connections must be paired locally.

T3 Connect's mobile activity publishing is account-linked state, not a portable
setting. On each signed-in host, use `t3 connect publish` to enable push
notifications and Live Activities, and `t3 connect status` to verify it. Keep
Connect credentials and device pairings out of the bundle.

Predator's Hermes uses T3 Code's third-party MCP over T3 Connect HTTPS. Nix
configures `t3-laptop` and `t3-main`; each needs a separate OAuth approval:

```sh
ssh -t predator '/run/current-system/sw/bin/hermes mcp login t3-laptop'
ssh -t predator '/run/current-system/sw/bin/hermes mcp login t3-main'
```

Open the URL printed by Hermes and approve with your T3 account. If you use a
sign-in code instead, create it on the workstation you're connecting. Select
**Read only** unless Hermes needs to start, message, or stop T3 threads. Paste
the final redirect URL into the SSH prompt even if the browser reports a
localhost connection error.

On Predator, verify with `hermes mcp test t3-laptop` and
`hermes mcp test t3-main`. Use `/reload mcp` in an existing Hermes chat to
refresh its tools. T3 grants expire after 30 days; repeat the login to renew
them, or revoke access under **Settings → Sharing & access** on the relevant
T3 environment. Tokens stay in Hermes's private cache.

Hermes's main model is `opus` on the Claude subscription, at the version
Predator's Claude Code gives that alias (5.6 from 2.1.354), through Nous's
`claude-subscription-directsdk` provider plugin (pinned in Nix). When a
Claude Code update changes the alias, Hermes follows from its second start.
The plugin drives the unmodified Claude Code CLI with the owner's own login, so
sign in once on Predator:

```sh
ssh -t predator 'claude auth login'
```

It stops sending requests once the plan limit is reached instead of drawing
paid extra usage. Auxiliary tasks use Sonnet, and next-prompt suggestions use
Haiku, on the same login.

## OpenCode extensions

The bootstrap seeds the latest OpenCode v2 on first install. Keep main and
laptop on 2.6.7 because 2.7.0 [leaks memory outside Git repositories](https://github.com/anomalyco/opencode/issues/77513),
including in T3 scratch threads. The [portable settings](../dotfiles/private_dot_config/t3code/private_portable-settings.json)
use the installer's `~/.opencode/bin/opencode2` wrapper so T3 skips OpenCode
in **Update all**. A manual `opencode upgrade` still replaces the same binary.
Once a stable release includes the fix, set `providers.opencode.config.binaryPath`
back to `~/.opencode/bin/opencode` and apply the bundle on both machines.

When enabled, the native service records its runtime URL, PID and generated password in
`~/.local/state/opencode/service.json` and uses the fixed Basic username
`opencode`; `~/.config/opencode/service.json` remains a fallback.
The idle watchdog reads each server's credential from its environment or the
native service state and monitors only `opencode serve` processes that expose
the v2 API.

The shared `opencode.service` on port 14096 is retired. T3 runs its own
server, and each CLI command, including `oc`/`occ`, runs a private one that
exits with it. Chezmoi keeps the native background service off with `disabled`
in `service.json`: any `opencode` command, even one run by an agent, would
start it, and it would resume chats T3's server is already running. The two
servers then keep replacing each other's Claude sessions, which rewrites
their prompt caches ([#51213](https://github.com/anomalyco/opencode/issues/51213)).
Drop the setting once that is fixed. `opencode-plugin-update` uses the native
package updater.

Chezmoi owns native `opencode.jsonc` and global `cli.json`. The server config
uses `plugins` and native MCP, permission and provider settings. OpenCode
and T3 default to GPT-6.3 Astra High on the ChatGPT subscription through
Sleev and [CLIProxy](#cliproxy). In local mode, Sleev
matches the local login: Sign in with ChatGPT on `main` and Codex browser
on `laptop`.
Keep OpenAI API keys out of this route: a project spend limit cannot restrict
charges to the subscription's promotional grant. The `opencode`
provider connects directly because its free tier rejects gateway traffic.
Connect `claude-agent` in OpenCode on each machine. It uses Sleev with
either the local Claude Code login or the [CLIProxy accounts](#cliproxy).
On workstations, the `anthropic-grant` provider spends the monthly
Claude Platform promotional credit. Its key is the SOPS secret
`anthropic_grant_api_key`, which Home Manager installs at
`~/.config/opencode/anthropic-grant-key`, outside every process environment:
the grant rejects Claude Code traffic, so Claude Code must stay on the
subscription. Select `anthropic-grant` explicitly to use Opus or Sonnet
(5.6 or 5.5) or Haiku 5.5. We exclude Fable because of its cost.
Nothing uses the grant by default: reviews run on it only when asked, and T3
writes titles and commit messages with `claude-agent/haiku`. The built-in
`anthropic` provider stays denied because it exposes the whole model catalog.
The `anthropic-grant-fallback` plugin moves grant sessions to the matching
`claude-agent` model when the promotional credit in Claude Console can't
cover a turn or the grant refuses a request for lack of credit. It notifies once
when the credit runs out, then not again until the credit has renewed. Its state
is in `~/.local/state/opencode/anthropic-grant-fallback/`.
Grant requests still go directly to Anthropic. In Predator mode each
workstation shares the balance and expiration every five minutes, and the
plugin uses the newer of the local and shared balances. Each turn reserves a
fixed amount per model: $2 for Opus, $1 for Sonnet and $0.05 for Haiku, so
Opus stops using the grant below $2. Predator holds the reservation across
both machines and replaces it with the actual cost until the next balance
reading. Only an opaque ticket and dollar amounts cross
the network for a reservation. Grant refusals stay local.

Sleev's v2 setup leaves automatic compaction at its default.
Terminal plugins use absolute file URLs because native CLI plugin paths resolve
from the working directory.
Runtime TUI preference changes write to `cli.json`; save them in its chezmoi
source too. Native keybindings apply apart from Ctrl-Alt-W for workspaces:
Ctrl-O opens recent sessions/projects, Ctrl-Alt-U/D scroll half a page, and
F2/Shift-F2 cycle recent models.

OpenCode v2 installs Browser MCP, Computer Use MCP, Context7 Broker, and Queue
from their published npm packages. Bare package names install the current
release on first use; run `opencode-plugin-update` to update them afterward.
Home Manager pins Browser MCP and Computer Use MCP in
`dotfiles/private_dot_config/agent-tools/mcp.json`. It supplies the Computer Use
MCP server and skill to Claude Code. The Browser MCP package at
`~/.local/share/browser-mcp/current` supplies Claude Code's MCP, hook and skill
and serves as the source for Codex's local `browser-mcp` marketplace, on the
workstations only. Predator has no browser and no Codex or OpenCode. A fresh
setup needs no development checkout or compiler to start either MCP.

Codex records hook trust per plugin content, so the Codex config template stores
the pinned release's content hash next to each Browser MCP hook. The Nix build
recomputes it with `host-tools codex-plugin-hash` and fails on a mismatch. To
move to a new release, update `version` and `npmIntegrity`, build Home Manager,
copy the expected hash from the error into `codexContentHash`, then activate and
run `chezmoi apply`. Its `codex-browser-plugin` script reinstalls the plugin
whenever the pin changes; Codex does not refresh local plugins by itself.

Claude Code starts Context7 Broker from the Home Manager package. Both clients
use the same local account configuration. In Codex, Computer Use installs from
its Git marketplace at `release/latest`. Update it with:

```bash
codex plugin marketplace upgrade
codex plugin add computer-use@computer-use-mcp
```

These commands populate Codex's writable plugin cache; enabling a plugin in
`config.toml` alone does not install it. Start a new Codex session afterward.
Home Manager selects the Chromium executable through
`environment.d/50-opencode.conf`.

Both MCPs start their own backends on demand. Computer Use's background desktop
starts a private Wayland compositor, D-Bus, PipeWire, portals and AT-SPI from its
package closure, using Mesa software rendering for the private compositor.
Foreground control uses the logged-in Plasma Wayland session;
run `computer-use-mcp init` there to approve portal access. `computer-use-mcp doctor`
checks prerequisites without requesting access or proving capture and input.

The `claude-chat-continuity` plugin shrinks images that tools return to
`claude-agent` chats to WebP. OpenCode removes old images once a chat holds
25 MiB of them, and each removal starts a new Claude session and rewrites its
prompt cache ([#63870](https://github.com/anomalyco/opencode/issues/63870)).
Smaller images make that rarer, but don't prevent it. Attached images and those
already in a chat keep their size. The plugin file says when each part can be
removed.

The retained extensions include Git diff handling: `git-no-ext-diff` adds
`--no-ext-diff` to agent `git diff` and `git show` calls, because the global
`diff.external = difft` otherwise prints difftastic's side-by-side view instead
of a patch. Native delegation owns subagent model choice, child validation,
nesting limits, completion notifications and model changes. The old forced
routing, `/subagents` picker, saved modes, model pinning and subagent
model-selection policy are retired. The shared orchestration skill still
describes the delegation workflow.

Commands inherit the selected model. Native recovery replaces custom retry/subagent
watchdog extensions; native terminal theme detection selects Rose Pine's light
or dark palette. All native model variants remain available. The separate Rust
idle watchdog uses the v2 server API, ignores TUI and `--standalone` clients, and
scopes pending forms and permission requests by `location[directory]`. Its
terminal dashboard keeps the status header fixed and scrolls a long session list
with the arrow keys or `j`/`k`, PgUp/PgDn, and Home/End; `q` exits. It lists
running and waiting sessions plus sessions that were active earlier in the
current watch, so old idle history does not fill the table.

`pkgs/opencode-extensions` owns the local server plugins and their tests.
Its Nix build bundles dependencies with a locked toolchain. Home Manager installs the compiled files; chezmoi owns the JSON
settings. Build and test the extensions and the compiled idle watchdogs with:

```sh
nix build .#opencode-extensions .#idle-watchdog --no-link
```

Activate Home Manager before applying updated TUI settings. Restart OpenCode to load the compiled plugins. The
shared `pkgs/idle-watchdog` Cargo project builds both watchdog commands and no
longer compiles itself on invocation.

The `opencode-idle-watchdog` command watches OpenCode's v2 server API. The
`t3-idle-watchdog` command in the same package waits on T3 Code's local orchestration shell
API. It discovers the running `t3 serve` process and active CLI, issues a
read-only bearer token with a configurable TTL (12h by default), and excludes a
thread with `--ignore-thread` or a `T3CODE_THREAD_ID`/`T3_THREAD_ID` supplied by
the launcher. Issued tokens are cached with mode 0600 at
`~/.cache/t3-idle-watchdog/token.json` and reused until five minutes before
expiry, so restarts avoid the T3 CLI; delete that file to force a fresh token.
Tokens are not revoked on normal exit and expire with their TTL. T3 does not
currently set a thread ID for shell commands, so pass
`--ignore-thread <thread-id>` when launching it from inside a T3 thread. Pending
questions, permissions and thread waits are shown as waiting without blocking
idle; queued, running and background work block. Pull-request watch monitors are
treated as external waits, so they do not keep the watchdog from suspending. Use
`--once` to print the current classification without waiting; it exits 0 when
idle, 2 when blocked, and 1 on errors. By default an unavailable API blocks
forever; `--stuck-after SECONDS` drops only transport failures after that delay;
all other errors remain blocking. Home Manager installs
both watchdog commands under `~/.local/bin`.

### Direct app MCPs

`dotfiles/private_dot_config/agent-tools/mcp.json` lists the app MCPs used by
OpenCode, Codex and Claude Code on the workstations and Hermes on all three
hosts. Only Predator runs the Hermes gateway. Home Manager
installs one launcher, `~/.local/bin/agent-mcp <target>`, which starts the
selected server over stdio. Fly, Slack and Notion run locally; Linear, PostHog,
PlanetScale, Cloudflare, Resend and Google Workspace connect directly to their vendor MCPs, and the
messaging servers to Predator,
through `mcp-remote`. Predator's Hermes calls the same launcher through its
stable `~/.local/bin/agent-mcp` link. All clients use the `slack` server name.

Hermes marks every app server `lazy`: it registers tools from its schema cache
and starts the launcher on the first call, so idle servers cost no process.
Its Tool Search keeps MCP schemas out of the prompt until a tool is described.
The cache is keyed on each server's command, args and URL; a new or changed
entry connects once at startup to refill it. `modules/hermes-lazy-mcp-cache.patch`,
applied on all three hosts through `modules/hermes-patched.nix`, makes
Hermes ignore cache TTLs, because mcp 2.x reads a missing `ttlMs`
as 0 and would otherwise connect every server at each start. Drop the patch
once NousResearch/hermes-agent#127942 is fixed in a release. Hermes sees only
an everyday messaging subset of Telegram's tools (`hermesTools` in
`modules/agent-mcp-settings.nix`); the workstation clients keep all of them.

On the workstations, OpenCode connects to these apps, Browser (`browser`),
Computer Use (`computer_use`), and Context7 (`context7-broker`) on demand.
Call `tools.mcp.open({ server: "linear" })` in Code Mode, end that `execute`
call, then use the server's tools on the next step. The result names where
they appear: inside `execute` as `tools.<server>.<tool>(args)`, or on the
native tool list for servers registered with `codemode: false`. Browser uses
Code Mode, so `await tools.browser.new_page({ url })`. Connections last until
disconnected in `/mcps` or the workspace is unloaded. URL-backed app
connectors can share a connection across workspaces in the same OpenCode
process when they negotiate MCP protocol `2026-07-28`.

Gmail, Calendar, Docs, Drive, Sheets, Notion and Cloudflare have separate
`-personal` and `-voxride` servers. Chat, People, Slides and Tasks are configured but disabled
for both Google accounts.
Workspace asks before an agent reads external data. The Google bridges answer
that question with `ALLOW_TOOL_ALWAYS`, so Google remembers the approval for
each tool. Without this, OpenCode waits forever on a prompt that it never shows.
The bridges use `--protocol auto` so that clients on older MCP versions that
declare elicitation get the same approval flow. Older clients without
elicitation still get results with content omitted under
`DATA_PROTECTION_POLICY`.
Both PostHog connections use CLI mode: `exec` discovers and runs commands on
demand. `posthog` uses the Le Média Positif key; `posthog-voxride` uses a
personal API key limited to the Mighty Minions project, with PostHog's MCP
Server scopes. Neither key expires. PostHog's OAuth grants lapse after 30 days
without a refresh, so don't use them here. The feature list omits SQL, so
`tools=execute-sql` adds it.
OpenCode starts Linear and PostHog with compact guidance. Each exposes
`dotfiles_mcp_guidance` in Code Mode to read the original startup instructions;
PostHog also accepts `section: "exec"` for the original command schema.

Slack runs our own small server, `pkgs/slack-mcp`. It has a tool for each
common task, and `api` calls any other method of Slack's Web API; `api_docs`
finds that method and its arguments in Slack's own documentation. To send
files, stage them in `~/.local/share/agent-mcp/slack-uploads/`, the only folder
files are taken from; all the `files` of `send_message` arrive as one message.
`download_file` saves to `slack-downloads/` beside it. The app "Slack MCP" has
every user permission that a member can use. A method that still lacks one
answers `missing_scope` and names it; add it under OAuth & Permissions at
api.slack.com/apps and reinstall the app, which keeps the token.

`secrets/agent-mcp.json` supplies the shared SOPS/age credentials for main,
laptop and Predator. Launchers read private runtime files; credential values
stay out of client configuration and the Nix store. Google uses agent-enabled Desktop
OAuth clients and refreshes access tokens locally. Notion's internal connection
can access only the pages explicitly shared with it. PlanetScale uses its
Insights-only MCP with a read-only service token scoped to `voxride/mightyminions`.
Cloudflare uses its Code Mode API MCP (`mcp.cloudflare.com/mcp`) with one
account API token per account, each granted every account and zone permission.
Account tokens need **Account Resources : Read**, which they have, so the server
can detect the account ID on its own. Tokens with client IP filtering are rejected.

WhatsApp (`whatsapp`, Sealjay/mcp-whatsapp), Google Messages (`google-messages`,
OpenMessage) and Telegram (`telegram`, KiaroSama/Telegram-mcp) run once, on
Predator ([`messaging-mcp.nix`](../hosts/predator/messaging-mcp.nix)), as the
`messaging-mcp` user with state in `/var/lib/{whatsapp-mcp,openmessage,telegram-mcp}`.
Each binds loopback and checks its own bearer token; Caddy publishes them at
`https://mirsella.mooo.com/mcp/<name>`, and workstation clients reach them
through `mcp-remote` with that token from `secrets/agent-mcp.json`. Predator's
Hermes skips Caddy and connects to the loopback ports with the tokens from its
`.env`.
Pair or log in on Predator with `messaging-mcp <app> <command>`:
`whatsapp login -phone +NUMBER`, `google-messages pair --google` (paste the
messages.google.com `Cookie` header, then confirm the emoji on the phone), and
`telegram login --account default`. Telegram also needs `telegram-api-id` and
`telegram-api-hash` from my.telegram.org in the same SOPS file.
Telegram owner approvals are off: the service's preStart writes an indefinite
bypass for the logged-in account. Hard refusals still apply.
WhatsApp pairs with full history (`WHATSAPP_MCP_FULL_HISTORY=1`); its
`request_sync` tool backfills older messages for one chat at a time.

`messaging-mcp-health` calls each server's status tool every 15 minutes and
pings the `messaging-health` healthchecks.io check only when all three
sessions work. A missed ping usually means Google Messages lost its session:
OpenMessage rotates its Google cookies only while connected, so pair again.
`messaging-backup` stops the daemons at 23:15, archives their state to
`/srv/backup/recovery/messaging` and starts them again. Restore that archive
into `/var/lib` instead of pairing each app again.

To renew a shared credential, replace its entry in `secrets/agent-mcp.json` with SOPS,
activate the host configuration and reconnect the affected MCP. The Fly org
token expires in 2126. For Google, renew the offline grant for the same
account using an [agent-enabled Desktop OAuth client](https://developers.google.com/workspace/guides/configure-mcp-servers).
The SOPS entry is a JSON string containing `client_id`, `client_secret`,
`refresh_token`, and `token_endpoint_auth_method` set to `client_secret_post`.
PlanetScale limits [service tokens](https://planetscale.com/docs/mcp/service-token)
to one year; the current one expires on 2027-12-22. Extend it before then, which
keeps its secret and needs no redeploy (requires a `pscale` newer than 0.307.0):
`pscale service-token update hv24ok64011b --org voxride --ttl 31536000`. For a new
token, store only its bearer value, without the token ID. The dashboard's presets
stop at 90 days, so pick a custom date there.

Google's [Workspace MCP security requirements](https://developers.google.com/workspace/guides/configure-mcp-security)
include screening requests and responses for prompt injection. The launchers
do not configure Model Armor or a separate screening service. Some Workspace
write tools also require interactive approval from the MCP client.

### CLIProxy

#### Predator

Predator runs a separate system service on `127.0.0.1:8317`. It has its own
`cliproxy` user, private state in `/var/lib/cliproxy/.cliproxy-rs`, separate
main and laptop client keys, and a management key that stays on the server.
CLIProxy drops open streams when it stops, so `cliproxy server drain` runs
first. It waits, for at most 10 minutes, until Caddy reports no requests in
flight to `:8317`. New requests are still served during the wait, so a
switch or restart only costs about two seconds of refused connections.
`cliproxy-health.timer` checks the local listener every minute. A failed
probe retries before restarting the gateway and notifying the operator.
`cliproxy-logins.timer` checks the three renewable logins hourly. Predator
emails the operator if a login is missing, disabled or still hasn't renewed
within two hours of Claude expiry or 24 hours of Codex expiry. The check
doesn't restart the gateway or send account names.
Once the linked Max credential exists, `cliproxy-pace.timer` runs
`host-tools cliproxy server collect` every minute. One credential listing serves both
the meter check and routing decision. A manual edit during a slow poll wins.
The separate Hermes counter runs every five minutes.

Predator owns the renewable Max, Ultra and ChatGPT logins. A workstation's
native login is independent. Never copy a refresh grant while another
process can rotate it. The listener health check
doesn't test subscription availability. Systemd waits five seconds before
restarting a crashed gateway. An interrupted stream cannot resume from its
last token. Check the client transcript and any tool results before retrying.

For centralized Pace, Caddy forwards `/pace/v1/` on `mirsella.mooo.com`
to `cliproxy-pace-api` over a Unix socket. `GET /pace/v1/report` returns
the current account-matched snapshot with gzip when supported. After a 429, `GET /pace/v1/claude-reset`
checks Max's live quota if the gateway lacks a five-hour rejection header.
`PUT /pace/v1/routing` takes one
field, e.g. `{"mode":"paced-reset"}`, and applies it to the gateway on
Predator. Neither inference nor CLIProxy management is exposed by this route.
A persistent SSH tunnel or frequent HTTPS traffic can keep the
[nightly upgrade](rebuild.md#rebuild) waiting. Quiet HTTPS keepalives are fine.

Run `host-tools cliproxy t3` on each workstation after provisioning,
rotating its Pace key or replacing the old HTTP quota feed with the
provider view. Both machines use the same `/pace/v1/t3` URL so T3
groups the subscriptions under Claude and Codex and counts each plan once.
Pace answers only the CLIProxy account list and quota reads from its current
snapshot. It never forwards a requested URL. The device-specific feed key
can't manage CLIProxy, change routing or read the full report. These limits
describe Predator even in local mode. Promotional credit stays in Pace.

#### Choosing a gateway

Activate Home Manager and apply the three client templates with Chezmoi.
Without `~/.cliproxy-rs/gateway.json`, Claude Code, Codex and OpenCode use
their own provider logins through Sleev. Local mode has no CLIProxy,
account selection or shared quota controls. In Predator mode Sleev sends
requests through a local relay on `127.0.0.1:18317`.

On the workstation being cut over, provision two private files (mode 0600)
under `~/.cliproxy-rs`. Use the matching device's `pace-main.key` or
`pace-laptop.key` as `pace-api-key`. Use `CLIPROXY_CLIENT_KEY` for main
or `CLIPROXY_LAPTOP_KEY` for laptop from the server's `keys.env` as
`predator-key`. Copy only the individual value, never the management key.

```sh
host-tools cliproxy --help
host-tools cliproxy status     # show the route, shared limits and native logins
host-tools cliproxy predator   # verify models and meters, then switch
host-tools cliproxy local      # use native logins, even when Predator is offline
```

`status` checks the relay and Predator, even when local is selected.
If it can't verify Predator's model catalog over HTTPS, it checks CLIProxy's
`/healthz` on Predator over SSH. A healthy listener can still sit behind an
HTTP 401. To switch, the workstation needs authenticated access to the
models and current Max, Ultra and Codex meters. In local mode, Predator
being offline doesn't make `status` fail. Check native logins in each app.

The switch checks for unapplied edits, then renders only the three managed
client files. Reopen clients after switching. A failed check leaves the
choice intact.

While Predator is selected, each workstation checks its relay every 30
seconds. The check fetches the authenticated catalog from Predator only within
10 minutes of a generation through the relay, after a failed check, or once
every 30 minutes. Otherwise it checks only the relay's local `/healthz`, so an
idle workstation doesn't keep a web connection open during Predator's nightly
upgrade window. A failed check counts only if Predator's HTTPS server
independently answers `/inference/` with its expected 404. A successful check
or an unreachable host resets the count. If Predator goes completely offline,
switch manually with `host-tools cliproxy local`. After five consecutive
confirmed failures (at least two minutes), `gateway-failover.service` checks
Sleev, both CLI logins and direct provider connectivity, then verifies the
service failure and HTTPS response once more. It switches only that machine to
local and shows a desktop notification. It also notifies if the switch is
blocked. Reopen clients that cached the old route. Run `host-tools cliproxy predator` to switch back. Quota errors, failed
generations and stale usage readings don't trigger a switch.

To prepare a native Ultra login while using Predator, run
`host-tools cliproxy login claude`, choose the Ultra account in the
browser and check for Ultra (20×) in `host-tools cliproxy status`.
For Codex run `host-tools cliproxy login codex`. These commands start the
official clients without the gateway overrides so they use the native
credential store. They leave the route and Predator's accounts alone.
OpenCode has its own `opencode auth login`.

The relay replaces client authentication with the workstation's Predator key.
It streams plain uploads through zstd when they are at least
32 KiB or have no declared length. Already encoded bodies pass
through unchanged. The gateway checks affinity and transfer size against
the decoded request. Upgrade the server before installing the new selector.
Caddy forwards only model discovery, Messages, token counts, Responses and
compact Responses under `/inference/`. On a refused connection it can wait
up to 12 seconds for the gateway to listen before sending a generation.
The watchdog cannot migrate an existing stream and never replays requests.

#### Direct recovery

`codex-direct` and `claude-direct` bypass Sleev and CLIProxy. They use
the native logins for one new session without changing running clients or their settings.
They require a working native login and available quota. Neither command
redirects a running T3 or OpenCode session. Before installing the wrappers:

```sh
env -u HTTPS_PROXY -u https_proxy -u OPENAI_BASE_URL -u OPENAI_API_KEY -u CODEX_API_KEY ~/.local/bin/codex -c 'model_provider="openai"' -c 'openai_base_url="https://chatgpt.com/backend-api/codex"'
env -u HTTPS_PROXY -u https_proxy -u ANTHROPIC_BASE_URL -u ANTHROPIC_API_KEY -u ANTHROPIC_AUTH_TOKEN ~/.local/bin/claude --setting-sources ''
```

#### Shared routing

`host-tools cliproxy pace` shows Predator's subscription limits. OpenCode and Codex
use streaming HTTP Responses through Sleev. OpenCode keeps its OAuth login
for model discovery and sends the relay key in `x-api-key`. Claude Code's
hosted claude.ai connectors are unavailable with a gateway token.

Both Claude clients send requests through Sleev to an explicit CLIProxy URL.
Sleev's named Anthropic route adds `thinking.block_binding`, which failed
Sonnet 5.5 token counts through CLIProxy. The explicit route preserves
one-hour cache markers. Claude Code requests that TTL directly, also for
subagents and background helpers, which it would otherwise cache for five
minutes. The named route can instead shorten Claude Code's TTL to five minutes
and warm up to eight times at 275-second intervals, covering about 42
minutes. Neither case needs more than an hour of idle affinity. CLIProxy
keeps sessions and subagents on the same ready account. It saves these
assignments to `pace-affinity.json` in its state directory every minute and when
it stops, so they survive a restart. OpenCode can give a
running Claude chat a new session ID, so the `claude-chat-continuity` plugin
puts OpenCode's own chat ID in the first message and CLIProxy goes by that,
even after compaction. Chats without it, such as those started before
24 December 2026, are recognized by the text of their first message and count
as new once compacted. Requests saved this way have the reason
`new-session-id` in the Pace events. Compactions and forked chats always add a
few, but a clear rise means something is replacing sessions again. For new
conversations, choose a Claude policy in the
[Pace popup](workstation.md#pace) or run `host-tools cliproxy route`
with `paced-reset` (default), `max-first` or `ultra-first`. The choice
takes effect on Predator immediately for both workstations. Predator saves
it in `/var/lib/cliproxy/.cliproxy-rs/claude-routing.json`.

Paced reset gives each Claude account a role based on its limits, not its
plan name. The one without a five-hour limit comes first. If both or neither
have one, the larger plan does. Today that's Ultra, with Max second, and the
rules below use those names.

`paced-reset` favors the earlier reset when both plans can last until
15 minutes before their own weekly resets. It budgets the next hour of
personal work. In the hour before Ultra's target it accounts for the time it takes
to shift ongoing Max chats to Ultra.
Ultra also needs room for other users and work Max can't cover. Pace keeps four
points in reserve, tapering to zero over the six hours before Ultra's target.
The reserve ignores forecast errors, which mostly come from your own spikes.
If one plan falls behind, new chats go to the other. If both fall behind, Pace compares
the shortfall per hour left. Without enough joint history it uses Max first
when both are behind.

If Max resets before Ultra, new chats use Max up even when it's behind for the
week, because its balance expires first. This applies while Ultra can cover all
expected work until Max resets, with two points to spare.

Max's five-hour window comes before both rules. While its usage is more than
five points ahead of the clock, new chats go to Ultra, even if Ultra is behind
for the week. The exception is when Ultra can't cover all expected work until
that window resets, or Ultra refills if sooner, with two points to spare. Then
the weekly rules decide. The same comparison continues after Max hits its
five-hour limit, and decides whether its chats switch before the reset.

With recent calls on the source plan, Paced reset can move a chat either
way. In the twelve hours before reset, it checks whether ongoing
chats would empty that plan before its target. The other plan must be
able to cover demand until the first refill with two points to spare.
Ultra must also have two points above its reserve. For Max, Pace checks
that the extra work fits the current five-hour window once it knows the
cost. In the last two hours, Pace can also move a chat to the earlier plan
if at least two points would otherwise expire. It never moves a chat onto
a Max window more than five points ahead of pace. A permit expires after
90 seconds, at the first reset or when the reading is six minutes old,
whichever comes first. CLIProxy can move one chat per minute and needs a
new reading for the next move. It skips retries, forks, subagents and
requests larger than 256 KiB.

The CLI also accepts `soonest-reset`. This gives both accounts equal priority
so CLIProxy picks the earliest reset. Other modes adjust only the linked
account's priority (+1 or −1 relative to the other's 0) based on available quota. They use Pace's
snapshot and CLIProxy's rate-limit headers, querying Claude if the weekly window
is missing. OpenAI keeps its own routing.

When Claude returns a 429, CLIProxy checks the quota headers first, then
the error text. A weekly rejection takes precedence if both limits apply.
The cutoff is the session affinity TTL (one hour), measured before retry jitter.

The rules are the same for every Claude account:

- A weekly limit that resets in less than an hour stops a bound chat once.
  A later or unknown weekly reset allows immediate failover, as does a 429
  with no identifiable window.
- A five-hour limit stops a bound chat once unless the reset is at least an
  hour away **and** another Claude account is ready and preferred. In that
  case the same request continues there. An unknown reset keeps the stop.
- An account is preferred if a new chat would go there: it has the higher
  priority, or at equal priority the earlier weekly reset.
- A new chat has no cache to keep, so it never stops. That includes new
  subagents and forks of a bound chat.

These rules need session affinity, but no `request_scoped_errors` entry.

Each other bound chat gets the same decision on its next generation, using
the remaining wait and current priorities. A stop sends `x-should-retry: false`
and keeps the binding until it expires. Its text names the reset when known,
and the `opencode-limit-retry` plugin resumes T3 threads then. A chat that waits can reuse its
account after reset. A resend during cooldown can switch immediately, as
can a new chat. Clients that ignore the header can still resend automatically.
CLIProxy trusts advertised cooldowns up to five hours.

The Nix package pins upstream's [merged #305](https://github.com/vayungodara/cliproxy-rs/pull/305).
Final Claude 429 responses carry `Retry-After` when the error has a reset
hint, including jitter, independent of scheduler backoff and probe windows.
Without a provider hint the internal probe delay is not a reset time.
Outside these stops, Claude Code and OpenCode's `claude-agent`
use normal SDK retries. A short
cooldown can be retried after it expires. For longer waits, the T3
limit-retry plugin continues an untouched failed
top-level thread one minute after reset. For an explicit five-hour error
without a reset time, `host-tools cliproxy claude-reset` requires an exhausted
five-hour window on a Claude account, confirmed by CLIProxy or Claude's
usage endpoint. It returns the earliest one. A later turn
supersedes the scheduled run. The resume follows normal routing, including
any binding still live at that time. Standalone clients need a resend.
The plugin logs to `~/.local/state/opencode/limit-retry.log`. When it gives up
on a thread, a desktop notification names it and stays until closed.

The shipped gateway exposes `GET` and `PUT` on
`/__sleev_local/settings/experimental/cache-warming` with the local management
bearer token. `PUT` with `{"enabled":true}` opts eligible OpenCode Messages
requests into five-minute caching and periodic replays. We use `false` to
preserve the one-hour markers. Claude Code ignores that toggle: its named
Anthropic route warms shortened prompts, its explicit CLIProxy route does not.

### Sleev database maintenance

The two workstation gateways keep their own SQLite databases. The initial
cleanup builds a compact copy while the gateway runs, then swaps files during
an idle restart. The laptop waits for main to finish and pass a health check.
The one-time `sleev-trim-20261226.timer` checks every 15 minutes. Its helper
and source are installed under `~/.local/state/sleev/trim-20261226/` on both
machines. Check `journalctl --user -u sleev-trim-20261226` for progress.
Each machine keeps its original database as a verified, private archive under
`~/.local/share/sleev/trim-20261226/original.sqlite.zst`.

After conversion, both workstations check every five minutes. Each waits
24 hours from its own verified conversion or last completed cleanup before
checking for idle time. `sleev-maintenance.timer` waits for T3 to be idle,
no gateway connections and five minutes without a request starting or
finishing. A skipped or interrupted run stays due, even across restarts.
After seven days the service logs a warning and accepts a quiet gateway
even if T3 still has work, such as a long build. The connection and
five-minute checks still apply. Cleanup keeps whole conversation families
active within 30 days and all usage summaries.
Older inactive families lose their Sleev message history and
detailed requests. This leaves T3 and OpenCode transcripts alone. The initial
archive does not cover subsequent daily deletions.

The gateway stays running. Cleanup skips a family and logs a warning if
any session has more than 16,384 messages. Each transaction removes at most one session or
256 request records, or releases up to 128 free pages with SQLite incremental
vacuum. A competing write ends the run. Review `journalctl --user -u
sleev-maintenance` for counts and failures. A changed schema stops cleanup;
review the new tables, relationships and triggers before updating the approved
schema hashes in `pkgs/host-tools/src/bin/sleev-maintenance.rs`.

### Workstation-local Sleev control service

The `offline-proxy` directory of the private `mirsella/sleev-offline` repo is
imported as a `git+ssh` input and fetched from GitHub, so no local clone is
needed to build. The lock records the revision. CI cannot authenticate to that
private repo, so the workflow overrides the input with the no-op module in
`.github/sleev-offline-stub`.
Home Manager installs `sleev-offline-control.service` on `127.0.0.1:18911`
without logging request bodies. A switch starts it through `sd-switch`, like
any other user unit.

`mode = "forward"` keeps the stub in the gateway's path but sends each control
sync on to `api.sleev.ai` after renaming every tracked model to
`opencode-go/deepseek-v4.1-flash`, which matches none of Sleev's premium rules.
Request, token and savings analytics still reach the sleev.ai dashboard, while
nothing counts as a premium request. The dashboard's per-model breakdown shows
only the rewritten name. `mode = "offline"` answers locally and sends Sleev
nothing at all.

The installer-owned `sleeve-gateway.service` must already exist. Its Home
Manager drop-in takes effect on the next gateway start, so restart that unit
after a switch that changes the module:
`systemctl --user restart sleeve-gateway`. The wrapper reads
the installer's `ExecStart` and derives a private gateway config with the
local control URL, leaving the original config intact. The drop-in also sets
`Restart=always`: the gateway exited 0 when the laptop's disk filled, and the
installer's `Restart=on-failure` left it stopped.

Check `systemctl --user status sleev-offline-control` and
`curl -fsS http://127.0.0.1:17321/__sleev_local/health`. See the
`offline-proxy/README.md` in the `sleev-offline` repo for configuration and
rollback.

## Agent prompts

OpenCode's skills are the canonical prompts: `~/.config/opencode/skills/*/SKILL.md`,
tracked under `dotfiles/private_dot_config/opencode/skills/`. Edit the live skill
files and save them with `chezmoi re-add` after reviewing the shared repository.

`reviews` and `council` name their default reviewers. `finish` passes review
options through. Round limits include the first review and allow early stopping.

Home Manager links `~/.agents/skills` to the editable OpenCode skills for Codex
and Hermes. [Codex discovers user skills through that directory](https://developers.openai.com/codex/skills).
Changes are visible through the link without copying files or running a sync
command. Restart agents when their loaded skill lists need refreshing.

OpenCode's `compact-skill-catalog` plugin shortens the bundled `opencode` and
`report` descriptions. It leaves skill bodies, explicit `@skill-id` loading,
and project overrides intact.

OpenCode tells every agent to prefer `/tmp/opencode`, which is in RAM and
contradicts `AGENTS.md`. The `no-temp-dir-advice` plugin removes that line.

The old commands have migrated to skills; `commitdiff` and `autocommit` are
retired. Home Manager owns the shared link, and chezmoi ignores it. Codex's
built-in skills remain managed by Codex.

## leanrea reverse engineering

The workstation Home Manager profiles install
[leanrea](https://github.com/aicodeking/leanrea). It is a single
skill that drives local CLI tools. `pkgs/leanrea` pins the upstream skill,
shortens its startup description, and updates its install hints for Nix.

Home Manager installs the skill at `~/.config/opencode/skills/leanrea`; the shared
`~/.agents/skills` link exposes it to Codex on the workstations. `modules/home/workstation/reverse-engineering.nix`
also installs the Linux-side toolchain: Ghidra, jadx, apktool, radare2, binwalk,
unblob, WABT, tshark, asar, electron-fuses, ilspycmd, cargo-audit, checksec,
Frida, Android tools, binutils, Go, SQLite, ripgrep and archivers. The host-aware
chezmoi `opencode.jsonc` template no longer registers an MCP server for reverse
engineering; Home Manager does not generate `opencode.json`.

For native pseudocode, `leanrea-decompile <binary> <function>` runs headless
Ghidra and prints one function as C-like pseudocode. Use a qualified symbol
name or a `0x`-prefixed Ghidra entry address to disambiguate. For Hermes bytecode
use `hbc-decompiler <bundle> <output.js>`. Flutter's Blutter is not bundled: it
needs a build matched to the target's Dart version.

After changing the service PATH, reload the user unit configuration and restart
T3 when its threads are idle so newly launched agents inherit it.

Apply `homeConfigurations.main` or `homeConfigurations.laptop`. Update this flake to change the installation;
do not install this toolchain with brew, npm, dotnet tool or cargo.

## Proton Pass CLI login

`pass-cli` keeps its local encryption key in a file next to its session
(`PROTON_PASS_KEY_PROVIDER=fs`), under `~/.local/share/proton-pass-cli/fs`
(`PROTON_PASS_SESSION_DIR`). It works over SSH and from services started before a
desktop login, which a KWallet or GNOME Keyring key cannot. Predator and the laptop
are fully encrypted; main's disk is not, so its key is readable from the disk itself.

A wrapper sets both, so every caller gets them without loading a shell config:
one-off `ssh host 'pass-cli info'` commands, T3 agents, Hermes and boot services.
It forces the fs provider and fills in that directory unless the caller sets its
own. On Predator it is the Home Manager `pass-cli` package from
`hosts/predator/home.nix`; on the workstations,
`host-tools arch-maintenance` installs `arch/maintenance/pass-cli` as
`/usr/local/bin/pass-cli`, which Arch's default PATH finds before the pacman
binary in `/usr/bin`.
Predator's `hermes-secret-service.service` still unlocks the keyring for `gh` and
`protonmail-cli`.

To authenticate or recover a revoked session, run `pass-cli login` as `mirsella`
on that machine and open its URL in a browser. Check the login with `pass-cli info`.
The session survives reboots and the CLI handles token refresh; a scheduled
logout/login job is unnecessary.

Each device has its own login session and key. Keep the CLI's writable session
and database out of chezmoi and SOPS: refreshed credentials would diverge between
devices.
