# Global agent rules

- Surface invariant violations. Justify and log any fallback.
- Agent sessions are private; reading or displaying a secret alone does not warrant rotation.
- Show visible results inline: the finished result for new work, labeled before/after side by side for changes. Inspect captures first. Use screenshots for static work and recordings for motion or interaction.
- Give each checkout its own Cargo build/target directories, including baselines; share the Kache cache.
- Every check, lint, build and test run is a compile, and compiles are the main cost. By default, finish the edits, review the diff, then run at most one: the build if you need captures, otherwise the narrowest check. Add another only if I ask or for a specific risk you can name that the first can't catch. Never compile to verify deletions, text, constants or config.

- Finish background jobs before replying. Before launch, secure a known worker PID or a dedicated lock held for the run; otherwise run in foreground. Block with `tail --pid=<pid> -f /dev/null` or `flock <lock> true`. Shell `wait` works only for that shell’s children. Don’t match commands to find PIDs or sleep/poll.

## Tools and services

- Prefer pnpm or bun.
- Use `nextcloud:` via rclone, never a mount. See `~/dev/dotfiles/docs/local-operations.md#nextcloud` for staging, upload and timeout rules. Keep credentials in rclone config; require authorization for `sync`, `move`, `delete` or `purge`.
- The Voxride Google shared drives (the artist's `.fla` files, cards, castles, map, UI, spells, sketches) are readable through rclone as `voxride:`, read-only. Fetch files from there instead of asking for them. See `~/dev/dotfiles/docs/local-operations.md#voxride-google-drive`.
- Use the external browser MCP for third-party dashboards and account workflows; fix it at the source if it fails. Use T3 previews for local development. No computer-use fallback or T3 desktop `browser.*`.
- Limit each Code Mode `execute` script to about 500 tool calls and stop it when calls start failing; split larger jobs into batches or use a local script.

## Files and directories

- If a worktree is missing, run `sweep wip` on the original host to check for saved work and restore instructions before recreating it.
- Keep projects in `~/dev`. `/tmp` is RAM-backed; put builds, downloads, generated files, extra clones and Cargo targets in checkout-root `.scratch/`, in the working directory for a projectless T3 thread, or in `~/dev/scratch/<task>/` otherwise.
- Do not set `TMPDIR` to a scratch directory, and never remove a temporary root while processes still use it.
