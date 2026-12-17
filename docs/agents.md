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

Chezmoi stores portable T3 preferences and project registrations in
`~/.config/t3code/portable-settings.json`. The Nix-built `t3-settings` helper
captures fields listed in `pkgs/host-tools/src/t3-settings-allowlist.json`.
It excludes credentials, provider environment variables, browser profiles,
saved connections, microphone devices, extra tracked project folders,
onboarding state and window geometry. Raw `~/.t3` and Electron profile
directories are ignored by chezmoi. Conversations and attachments need a
separate backup.
T3 launches its own OpenCode server for providers without `serverUrl`.
The drop-in installed by `bootstrap-agent-tools` sets their `OPENCODE_CONFIG`
to the packaged config before every T3 service start. It hides native
scheduling, delegation, and session/worktree tools in T3. Standalone OpenCode
keeps those tools and owns the shared queue. The packaged config also
rewrites T3's "every re-check is a new `delegate_task`" rule so review
re-checks continue the same reviewer thread; the plugin warns in OpenCode's
log when T3 changes that sentence. Use a separate provider instance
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
A managed client or server key that the running T3 version's server binary
and client assets never mention is retired. Capture leaves it out of the
bundle, apply deletes it from live settings, and both warn so the entry can be
removed from the allowlist.
When a repository update adds new portable fields, rebuild the `t3-settings`
helper before running `chezmoi apply` with the updated bundle.

Capture writes a version 2 snapshot of all allowlisted persisted values,
including explicit `false` and `null`. Empty maps are omitted, since apply
treats them like absent keys. Apply resets omitted managed keys to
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
into the chezmoi-managed bundle. When both sides changed, sync stops with both
diffs and leaves settings unchanged. Resolve a conflict with
`t3-settings sync --force-capture` (live wins) or `--force-apply` (bundle wins);
after a live-wins capture, run `chezmoi re-add` to save it to the source. The
hook skips when no T3 server is running and passes `--dry-run` when chezmoi is
previewing. There is no background watcher. Every overwrite, adoption, and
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
changes are reported and left for `chezmoi re-add`; a conflict stops the hook
and leaves both sides unchanged. Resolve it with the force flags, then run
`re-add` if live settings won. Chezmoi's usual automatic commit and push apply.
Review other repository changes before `re-add`; automatic commits can include
unrelated staged changes, and the captured bundle includes project script
commands and URLs. On each receiving machine, `chezmoi update` must first pull
the repository successfully; it does not resolve Git conflicts or divergent work
for you. `chezmoi update --apply=false` only pulls and does not sync settings.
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

Hermes's main model is Opus 5.5 on the Claude subscription, through Nous's
`claude-subscription-directsdk` provider plugin (pinned in Nix). The plugin
drives the unmodified Claude Code CLI with the owner's own login, so sign in
once on Predator:

```sh
ssh -t predator 'claude auth login'
```

It stops sending requests once the plan limit is reached instead of drawing
paid extra usage. Auxiliary tasks use Sonnet, and next-prompt suggestions use
Haiku, on the same login.

## OpenCode extensions

The bootstrap seeds the latest OpenCode v2 on first install. T3 and the CLI
updater own subsequent releases.
Its service runs `~/.local/bin/opencode`.
The native service records its runtime URL, PID and generated password in
`~/.local/state/opencode/service.json` and uses the fixed Basic username
`opencode`; `~/.config/opencode/service.json` remains a fallback.
The idle watchdog reads each server's credential from its environment or the
native service state and monitors only `opencode serve` processes that expose
the v2 API.

The shared `opencode.service` on port 14096 is retired. The CLI and T3
use their own or the lazily started background service.
The Nushell `oc`/`occ` shortcuts use that discovery; `opencode-plugin-update`
uses the native package updater.

Chezmoi owns native `opencode.jsonc` and global `cli.json`. The server config
uses `plugins` and native MCP, permission and provider settings. OpenCode
and T3 default to GPT-6.3 Astra High on the ChatGPT subscription through
Sleev and [CLIProxy](#cliproxy). Without the `codex-enabled` marker, Sleev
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
subscription. Select `anthropic-grant` explicitly to use Opus 5.5, Sonnet 5.5
or Haiku 5.5. We exclude Fable because of its cost.
T3 writes titles and commit messages with
`anthropic-grant/claude-haiku-5-5`. The built-in `anthropic` provider stays
denied because it exposes the whole model catalog.
The `anthropic-grant-fallback` plugin moves grant sessions to the matching
`claude-agent` model when the promotional credit, read through CodexBar, can't
cover a turn or the grant refuses a request for lack of credit. Its state is in
`~/.local/state/opencode/anthropic-grant-fallback/`.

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
OpenCode, Codex and Claude Code on the workstations and Hermes on laptop and
Predator. Home Manager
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
applied on laptop and Predator through `modules/hermes-patched.nix`, makes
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
separate OAuth grant per host, scoped to Mighty Minions. The bridge keeps its
rotating token in private state under `~/.local/state/agent-mcp/posthog-voxride/`.
Authorize each host separately rather than copying its OAuth state.
OpenCode starts Linear and PostHog with compact guidance. Each exposes
`dotfiles_mcp_guidance` in Code Mode to read the original startup instructions;
PostHog also accepts `section: "exec"` for the original command schema.

For Slack attachments, stage the file in `~/.local/share/agent-mcp/slack-uploads/`
and pass its absolute path to `file_upload`. Set `initial_comment` to send
the caption and attachment together. The Slack user grant needs `files:write`.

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
token expires after one year. For Google, renew the offline grant for the same
account using an [agent-enabled Desktop OAuth client](https://developers.google.com/workspace/guides/configure-mcp-servers).
The SOPS entry is a JSON string containing `client_id`, `client_secret`,
`refresh_token`, and `token_endpoint_auth_method` set to `client_secret_post`.
For PlanetScale, issue a new
[service token](https://planetscale.com/docs/mcp/service-token) before expiration
and store only its bearer value, without the token ID.

Google's [Workspace MCP security requirements](https://developers.google.com/workspace/guides/configure-mcp-security)
include screening requests and responses for prompt injection. The launchers
do not configure Model Armor or a separate screening service. Some Workspace
write tools also require interactive approval from the MCP client.

### CLIProxy

#### Predator pilot

Predator runs a separate system service on `127.0.0.1:8317`. It has its own
`cliproxy` user, private state in `/var/lib/cliproxy/.cliproxy-rs`, separate
main and laptop client keys, and a management key that stays on the server.
`cliproxy-health.timer` checks the local listener every minute. A failed
probe retries before restarting the gateway and notifying the operator.
`cliproxy-pace.timer` collects quotas and updates priority once the linked
Max credential exists. It does not exchange preferences with the desktops.

During the pilot, leave the production logins and refresh timers on their
current hosts. Test with short-lived access credentials only. Never copy a
refresh grant while another process can rotate it. The listener health check
doesn't test subscription availability. Systemd waits five seconds before
restarting a crashed gateway. An interrupted stream cannot resume from its
last token. Check the client transcript and any tool results before retrying.

For centralized Pace, Caddy forwards `/pace/v1/` on `mirsella.mooo.com`
to `cliproxy-pace-api` over a Unix socket. `GET /pace/v1/report` returns
the current account-matched snapshot. After a 429, `GET /pace/v1/claude-reset`
checks Max's live quota if the gateway lacks a five-hour rejection header.
`PUT /pace/v1/routing` takes one
field, e.g. `{"mode":"auto"}`, and applies it to the local gateway on
Predator. Neither inference nor CLIProxy management is exposed by this route.
Use short HTTPS requests: a persistent SSH tunnel or an open connection on
443 can keep the [nightly upgrade](rebuild.md#rebuild) waiting.

#### Choosing a gateway

Activate Home Manager before applying the three client templates with
Chezmoi. With `gateway` installed, those templates point Sleev at the
workstation's selector (`127.0.0.1:18317`). Open new clients to pick up the
templates. Existing clients configured for port 8317 still go directly to
local CLIProxy. The selector defaults to local and reads `gateway.json`
under `~/.cliproxy-rs` for each request.

On the workstation being cut over, provision two private files (mode 0600)
under `~/.cliproxy-rs`. Use the matching device's `pace-main.key` or
`pace-laptop.key` as `pace-api-key`. Use `CLIPROXY_CLIENT_KEY` for main
or `CLIPROXY_LAPTOP_KEY` for laptop from the server's `keys.env` as
`predator-key`. Copy only the individual value, never the management key.
Both backends need their own working provider logins.

```sh
gateway status     # current selection and local selector availability
gateway predator   # check models and current Max, Ultra and OpenAI meters
gateway local      # check local models and switch back without reaching Predator
```

Each switch affects future requests and Pace reads. It neither restarts a
client nor moves an open stream. A failed check leaves the choice intact.
Predator mode disables workstation peer sync, even on API errors. Local
mode restores it. Neither mode transfers OAuth ownership. The local T3
management panel continues to show the local gateway.

The selector replaces client authentication with the selected gateway key.
Caddy forwards only model discovery, Messages, token counts, Responses and
compact Responses under `/inference/`. On a refused connection it can wait
up to 12 seconds for the gateway to listen before sending a generation.
There is no automatic switch or replay after a stream starts.

#### Direct recovery

`codex-direct` and `claude-direct` bypass Sleev and both gateways. They use
the native logins for one new session without changing running clients or their settings.
They require a working native login and available quota. Neither command
redirects a running T3 or OpenCode session. Before installing the wrappers:

```sh
env -u HTTPS_PROXY -u https_proxy -u OPENAI_BASE_URL -u OPENAI_API_KEY -u CODEX_API_KEY ~/.local/bin/codex -c 'model_provider="openai"' -c 'openai_base_url="https://chatgpt.com/backend-api/codex"'
env -u HTTPS_PROXY -u https_proxy -u ANTHROPIC_BASE_URL -u ANTHROPIC_API_KEY -u ANTHROPIC_AUTH_TOKEN ~/.local/bin/claude --setting-sources ''
```

#### Workstations

On main and laptop, `cliproxy.service` starts at login. Open
[Machine Room](http://localhost/) or the [dashboard](http://localhost/cliproxy/)
on that workstation. Proton Pass stores the dashboard password under
`CLIProxy – main & laptop`. Each machine has its own client key, OAuth
sessions and routing state in `~/.cliproxy-rs`. The service creates keys and
`config.yaml` on first start, then preserves dashboard edits.

To link an existing Claude Code login, run
`host-tools cliproxy-sync-claude --link howard` once per machine.
`cliproxy-claude.timer` copies the access token every two minutes if it
changed. Claude Code owns the refresh token. Remove `auth/claude-native.json`
from the CLIProxy directory to unlink it before changing the native login.
Use **Connect account** for additional subscriptions on each machine. Set
the credential note to the name you want in [Pace](workstation.md#pace).

Check `host-tools pace` for each account's limits. T3 reads
the same gateway through its local CLIProxy usage source. Its management
key stays out of portable settings. To enable Claude routing after sign-in:

```sh
touch ~/.cliproxy-rs/claude-enabled
chezmoi apply ~/.claude/settings.json ~/.config/opencode/opencode.jsonc
```

Restart running Claude sessions. Claude Code's hosted claude.ai connectors
are unavailable when it uses the gateway token.

To link Codex CLI and OpenCode to the same ChatGPT subscription on each
machine, sign into Codex with ChatGPT first, then run:

```sh
host-tools cliproxy-sync-codex --link
touch ~/.cliproxy-rs/codex-enabled
chezmoi apply ~/.codex/config.toml ~/.config/opencode/opencode.jsonc
```

`cliproxy-codex.timer` checks the native login every five minutes and asks
Codex to renew it within 12 hours of expiry. Only Codex holds the refresh
token. Remove `~/.cliproxy-rs/auth/codex-native.json` before changing accounts.
Both clients use streaming HTTP Responses through Sleev. OpenCode keeps its
OAuth login for model discovery and sends the local client key in `x-api-key`.
To return either provider to the original Sleev route, remove its `-enabled`
marker and repeat the corresponding `chezmoi apply` command.

Both Claude clients send requests through Sleev to an explicit CLIProxy URL.
Sleev's named Anthropic route adds `thinking.block_binding`, which failed
Sonnet 5.5 token counts through CLIProxy. The explicit route preserves
one-hour cache markers. Claude Code requests that TTL directly, also for
subagents and background helpers, which it would otherwise cache for five
minutes. The named route can instead shorten Claude Code's TTL to five minutes
and warm up to eight times at 275-second intervals, covering about 42
minutes. Neither case needs more than an hour of idle affinity. CLIProxy
keeps sessions and subagents on the same ready account. For new
conversations, choose a Claude policy in the
[Pace popup](workstation.md#pace) or run `host-tools cliproxy-route-claude`
with `auto`, `soonest-reset`, `max-first` or `ultra-first`. The choice takes
effect immediately and persists in `~/.cliproxy-rs/claude-routing.json`.
In local peer mode the laptop starts a two-way SSH sync every minute. Changing the mode or
turning sync back on triggers an immediate exchange from either host.
The receiving gateway applies the choice on its next minute tick.
The newest edit wins, including after a disconnection. The two hosts also
exchange hourly quota readings and ten-minute success counts for matching
accounts and plans to estimate your share of usage. `--sync false` disables
both imports and exports. `--sync true` enables them. `--export` prints the
shared mode, timestamp and host, or `null` when sync is off.

`cliproxy-route-claude.timer` reapplies the policy locally each minute.
Auto sends new chats to Max by default. It reserves the higher of forecast
and steady Ultra demand until Ultra's final hour, plus two percentage points.
It spends any surplus when Ultra resets within 24 hours or Max runs more
than five points ahead of its five-hour pace (over 45% used after two hours).
Ultra takes priority in its last hour. If only one account is available,
it takes new chats.

Only Auto can override a ready Max binding. In Ultra's final hour, if at
least one weekly point looks likely to expire unused, the timer gives
CLIProxy a transfer permit for up to 90 seconds. It expires by reset or
when the reading is six minutes old. The local scheduler patch can move
one chat per minute per gateway on its next generation request. It skips
retries, forks and subagents. To limit cache rebuilds it accepts requests
up to 256 KiB, or 1 MiB with at least three points to spare. Request size
is a proxy for cache cost. Auto never moves a ready Ultra chat back to Max.

`soonest-reset` gives both accounts equal priority
so CLIProxy picks the earliest reset. Other modes adjust only Howard's priority
(+1 or −1 relative to Voxride's 0) based on available quota. They use Pace's
snapshot and CLIProxy's rate-limit headers, querying Claude if the weekly window
is missing. OpenAI keeps its own routing.

The linked native Claude account uses a `request_scoped_errors` rule with
`action: stop-and-cooldown` for HTTP 429 bodies that name a five-hour or
session limit. The current request stops and releases its binding. A manual
resend or new conversation can use the other ready account during cooldown.
CLIProxy trusts advertised cooldowns up to five hours. Weekly limits and
ambiguous 429s still allow immediate failover. Removing the rule from
`claude-native.json` restores normal failover; token refreshes preserve edits.

The Nix package pins upstream's [merged #305](https://github.com/vayungodara/cliproxy-rs/pull/305).
Final Claude 429 responses carry `Retry-After` when the error has a reset
hint, including jitter, independent of scheduler backoff and probe windows.
Claude Code and OpenCode's `claude-agent` use normal SDK retries. A short
cooldown can be retried after it expires. For longer waits, the T3
limit-retry plugin continues an untouched failed
top-level thread one minute after reset. For an explicit five-hour error
without a reset time, `host-tools cliproxy-claude-reset` requires an exhausted
five-hour window on the linked Max account, confirmed by CLIProxy or Claude's
usage endpoint. Ultra has no five-hour window. A later turn
supersedes the scheduled run. The resume uses normal routing at that time;
it does not reserve a particular credential. Standalone clients need a resend.

The shipped gateway exposes `GET` and `PUT` on
`/__sleev_local/settings/experimental/cache-warming` with the local management
bearer token. `PUT` with `{"enabled":true}` opts eligible OpenCode Messages
requests into five-minute caching and periodic replays. We use `false` to
preserve the one-hour markers. Subscription limits weigh cache writes at 1.25×
input for both TTLs and reads at 0.025×
([measurement](https://zenn.dev/tksfjt1024/articles/25c0ab111c277c?locale=en)),
so one hour only removes misses. Replaying both workstations' traffic since
October with those weights, warmed five-minute caching used about 10% more of
the limit and unwarmed five-minute caching about 61% more. Warming only pays
off on usage credits, which bill at API prices. Claude Code ignores that
toggle: its named Anthropic route warms shortened prompts, its explicit
CLIProxy route does not.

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

`reviews` and `council` name their default reviewers and continue the same
reviewer for re-checks. `council N` sets a target score. `finish` passes
review options through. Round limits include the first review and allow
early stopping.

Home Manager links `~/.agents/skills` to the editable OpenCode skills for Codex
and Hermes. [Codex discovers user skills through that directory](https://developers.openai.com/codex/skills).
Changes are visible through the link without copying files or running a sync
command. Restart agents when their loaded skill lists need refreshing.

OpenCode's `compact-skill-catalog` plugin shortens the bundled `opencode` and
`report` descriptions. It leaves skill bodies, explicit `@skill-id` loading,
and project overrides intact.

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
