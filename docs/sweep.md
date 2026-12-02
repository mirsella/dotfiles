# Sweep

`sweep` in `pkgs/host-tools` owns agent workspace cleanup. The timer in
`modules/home/agent-tools.nix` runs `sweep auto` hourly. In T3 portable
settings, `server.storageCleanup` controls only logs and browser artifacts;
leave T3's worktree cleanup rules unset.

## Inspect and keep work

- `sweep` lists workspaces, branch, path, size and expiry or reason to keep
  them. `sweep status --json` feeds the sortable Nushell table in
  `dotfiles/private_dot_config/nushell/sweep.nu`.
- `sweep keep PATH [--for 2d]` holds the entire workspace containing `PATH`.
  `sweep keep` lists holds; `sweep unkeep PATH` releases the original path.
  Holds are in `keep.json` next to `reported.json`. `git worktree lock` also
  keeps a worktree indefinitely.
- `sweep clean 1h` (also `30m`, `2d`, `today`) asks before removing work
  idle that long. Manual and timer runs share a lock. For explicit removal
  outside sweep, use the normal Git worktree or filesystem command after
  verifying the target and any unsaved changes.

## Cleanup and recovery

- After three idle days, sweep removes task scratch, T3 scratch folders and
  worktrees, and OpenCode worktrees. After seven, it removes linked
  worktrees under `~/dev`, unused T3 scratch, and workspaces whose thread is
  gone. Plain workspace folders follow scratch rules. Git repositories
  inside package caches or under `CACHEDIR.TAG` are excluded.
- Before removing a workspace, save what Git would lose. Up to 100 MiB of
  uncommitted changes (excluding ignored files) and a detached unreferenced
  `HEAD` go on a never-pushed `sweep/wip/<date>-<name>` branch using a
  scratch index. A nested clone with unpushed commits, a stash, or saved
  WIP gets a bundle under `$XDG_DATA_HOME/sweep/bundles`. Commits already on
  the remote default branch need no copy. `sweep wip` lists saved work and
  restore steps; `saved.json` tracks its 30-day retention.
- Sweep removes worktrees in parallel while holding their Git worktree
  locks, and keeps any tree locked, moved, or changed since inspection.
  Use `sudo -n` for files owned by another user. Delete a removed
  worktree's branch once the default branch contains it; otherwise forget
  the cleanup record after 60 days (`branches.json`).
- Preserve anything sweep cannot verify. Too much unsaved data, a
  broken or bare repository, or a nested worktree outside the workspace
  warrants one notification until its state changes. A change to T3 data
  shape fails with a notification. `$XDG_STATE_HOME/sweep/reported.json`
  tracks notices. The transient `sweep-attention-*` unit keeps actions
  available: Copy puts the list and T3 links on the clipboard; Ask T3
  Code opens a thread in `~/dev/dotfiles` on that host with those links.
  In Plasma, Minimize keeps the notice in history; Close removes it.
- Check cheap signs of activity first: directory times, Git administrative
  paths (HEAD, index, reflog), T3 thread activity and OpenCode sessions.
  In-place file edits do not count as activity. Walk directories only for
  an idle, clean worktree, while loading T3 state. Cache sizes in
  `sizes.json` until those activity signs change.
