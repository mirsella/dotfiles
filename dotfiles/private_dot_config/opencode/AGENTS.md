# Global agent rules

- Surface invariant violations. Justify and log any fallback.
- Agent sessions are private; reading or displaying a secret alone does not warrant rotation.
- Show visible results inline: the finished result for new work, labeled before/after side by side for changes. Inspect captures first. Use screenshots for static work and recordings for motion or interaction.
- In T3 Code, before ending a turn, call `t3_background_wait` for any background command you're waiting on, so the thread's status shows as waiting.
- Give each checkout its own Cargo build/target directories, including baselines; share the Kache cache.
- Every check, lint, build and test run is a compile, and compiles are the main cost. By default, finish the edits, review the diff, then run at most one: the build if you need captures, otherwise the narrowest check. Add another only if I ask or for a specific risk you can name that the first can't catch. Never compile to verify deletions, text, constants or config.

## Tools and services

- Never reboot or power off Predator unless I ask for that directly, or you ask and I confirm I'm next to it and can restart it by hand. It often hangs while rebooting. "Deploy", "finish" or "do all" is not such a request. See `~/dev/dotfiles/hosts/predator/AGENTS.md`.
- Prefer pnpm or bun.
- When updating dependencies, review overrides, pins and patches too: update those that hold back a newer version and remove those no longer needed.
- Use `nextcloud:` via rclone, never a mount. See `~/dev/dotfiles/docs/local-operations.md#nextcloud` for staging, upload and timeout rules. Keep credentials in rclone config; require authorization for `sync`, `move`, `delete` or `purge`.
- Use the external browser MCP for third-party dashboards and account workflows; fix it at the source if it fails. Use T3 previews for local development. No computer-use fallback or T3 desktop `browser.*`.
- Limit each Code Mode `execute` script to about 500 tool calls and stop it when calls start failing; split larger jobs into batches or use a local script.

## Files and directories

- If a worktree is missing, run `sweep wip` on the original host to check for saved work and restore instructions before recreating it.
- Keep projects in `~/dev`. `/tmp` is RAM-backed; put helper scripts, screenshots, builds, downloads, generated files, extra clones and Cargo targets in checkout-root `.scratch/`, in the working directory for a projectless T3 thread, or in `~/dev/scratch/<task>/` otherwise.
- Do not set `TMPDIR` to a scratch directory, and never remove a temporary root while processes still use it.
