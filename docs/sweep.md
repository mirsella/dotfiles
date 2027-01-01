# Sweep

`sweep` in `pkgs/host-tools` owns agent workspace cleanup, the Cargo build
directories inside those workspaces, package cache leftovers and, on workstations,
old desktop Trash and [what agents leave in the main checkouts](#checkout-scratch).
The timer in `modules/home/common/agent-tools.nix` runs `sweep auto` hourly.
Hosts without `programs.agent-tools.sweepDesktop` (set by
`modules/home/workstation/default.nix`) set `SWEEP_ONLY=workspaces,builds,caches`
for the timer and the `sweep` command. Predator keeps its own 30-day Trash
timers and stores recovery bundles and their index on `fast/sweep`. In T3 portable
settings, `server.storageCleanup` controls only logs and browser artifacts;
leave T3's worktree cleanup rules unset.

## Inspect and keep work

- `sweep` (or `sweep status`) lists everything sweep manages, one row per
  workspace, build directory, Trash folder or cache, with its category, size,
  branch, path and expiry or reason to keep it. `--only` narrows it to some of
  `workspaces`, `builds`, `trash`, `caches` and `scratch`, comma-separated. `sweep --json`
  prints the same rows as JSON with a `category` field; in Nushell,
  `sweep --json | from json` gives a sortable table. `eligible_at` estimates
  when the retention is met, even if a Git dependency still blocks removal.
  `due` is the scheduled cleanup time when no blocker remains. Trash and cache
  rows group the files that expire on the same day. For shared T3 workspaces,
  the reason lists the threads, provider sessions and enabled schedules that
  still need the directory. A completed run can leave a thread unsettled.
  An idle side chat in the same checkout inherits its parent's settlement
  unless it was reopened afterward. Recent activity, pins, snoozes and
  pending work still protect the checkout. Sweep counts idle side chats
  waiting on the same parent together, for example `is snoozed (3 side chats)`.
  It lists running chats, separate holds and ordinary forks individually.
- `sweep keep PATH [--for 2d]` holds the entire workspace containing `PATH`,
  except its unused [build directories](#build-directories).
  `sweep keep` lists holds; `sweep unkeep PATH` releases the original path.
  Holds are in `keep.json` next to `reported.json`. `git worktree lock` also
  keeps a worktree indefinitely.
- `sweep clean --dry-run` previews what the hourly run would remove now, in
  every category; drop `--dry-run` to confirm, or pass `--yes` to skip the
  question. `--only` narrows it. Sweep shows eligible workspaces it cannot
  save. After confirmation it takes the shared lock, rechecks the confirmed
  list and any new holds, and reports the space the filesystem gained. An
  hourly run skips a busy lock and tries again at its next scheduled time.
  Previews report broken Git checkouts as they are. Only `sweep auto`
  attempts the packed-ref repair described below.
  For explicit removal outside sweep, use the normal Git worktree or
  filesystem command after verifying the target and any unsaved changes.
- `sweep clean --within 3d --dry-run` previews bringing forward everything in
  the forecast's “3 days” group. `--within` matches an upcoming cleanup time.
- `sweep clean --only workspaces --older-than 1h` replaces one category's
  retention with an age (`30m`, `6hr`, `2d` or `today`); it needs exactly one
  `--only` category and cannot be combined with `--within`. Ownership, lock
  and process checks still apply.

## Restore saved work

Run `sweep wip` on the host that removed the workspace. It lists each save,
its remaining lifetime and a `sweep restore` command with a unique ID.
If the workspace name is unambiguous, you can use it directly:

```sh
sweep restore curl-h2-pause
```

This creates `./curl-h2-pause-restored`. Use `--into PATH` to choose another
new directory. Sweep refuses an existing destination. Restoring leaves the
save intact and does not restart its 30-day lifetime.

Loose notes and sources go in the new directory. Sweep opens each saved WIP
branch in a detached worktree (`worktree`, `worktree-2`, …). If the original
repository still exists, it owns that worktree. Otherwise Sweep rebuilds
`restored.git` from its bundle or archive, including symbolic refs and the
stash stack. With no WIP branch it checks out `HEAD` if available. If a
partial clone never downloaded the files at `HEAD`, Sweep restores its refs
and tells you how to reconnect the remote. Additional repositories go under
`repo-2`, `repo-3`, ….

## Cleanup and retention

On Predator the Home Manager `~/.t3` marker means T3 is deliberately
absent. Any other unexpected file or broken link still blocks owner checks.
Only `tank/scratch` mounted at `~/dev/scratch` is allowed as a mounted
parent of a task. A mount at or inside a task still blocks removal.
Sweep skips `.Trash`, `.Trash-*` and `lost+found` at the root of task
scratch. The mounted filesystem's Trash has its own retention policy.

- After three idle days, sweep removes every managed workspace: scratch with
  a settled T3 owner or none (including `~/dev/scratch`), T3 workspaces whose
  thread is gone, OpenCode worktrees, and linked worktrees under `~/dev`.
  Owner activity restarts the three days. Active owners and unreadable owner
  state keep the workspace. A thread handed to another machine counts as
  settled on the old host from the move, even if it was never settled there;
  a pin or snooze on the old copy still holds the workspace, and so does a
  move in progress. `--older-than` overrides the idle period;
  ownership checks still apply.
  While T3's server is down, its threads cannot be checked, so every
  workspace a thread is bound to stays. `sweep clean --t3-offline` reads them
  from T3's database instead: an unfinished run or unresolved request keeps
  the workspace, and so does a thread whose last run failed, for a week,
  because the database does not record whether a usage limit stopped it.
  A server that is starting counts as down until it writes its runtime file,
  so do not start T3 while this runs.
- Before removing a workspace, save what Git would lose. Up to 100 MiB of
  uncommitted changes (excluding ignored files) and a detached unreferenced
  `HEAD` go on a never-pushed `sweep/wip/<date>-<name>` branch using a
  scratch index. A nested clone with unpushed commits, a stash, or saved
  WIP, and a bare repository with refs, get standalone recovery files under
  `$XDG_DATA_HOME/sweep/bundles` (normally `~/.local/share/sweep/bundles`).
  Sweep restores and verifies each repository
  before removing the source. It saves ordinary repositories as Git bundles
  and shallow repositories as `.tar` archives of the verified bare repository,
  preserving the history boundaries that Git bundles cannot carry.
  A bundle leaves out history that a primary checkout under `~/dev` also has
  on its remote default branch (`origin/HEAD`), and `sweep wip` names that
  checkout. Restoring copies the history back from it, so the result stands
  alone; if the checkout is gone, fetch or clone its repository there first.
  Sweep saves the full history when no complete checkout shares any. Shallow
  and partial clones always get a full archive.
  For a partial clone, Sweep can archive the available history if Git
  identifies every missing object as a blob promised by a remote. It checks
  that the archive lacks exactly those blobs and contains every file on
  each WIP branch. Other gaps block cleanup. Sweep never fetches or pushes.
  The archive omits the original remote URL. You only need it to fetch
  missing history.
  A Git LFS pointer cannot recover an unpublished payload. Sweep keeps
  workspaces with LFS edits or repositories it needs to archive that have
  local LFS objects or custom LFS storage. Restore leaves LFS pointers
  in place without downloading their contents.
  Sweep also saves refs from Git repositories inside package caches, directories with
  `CACHEDIR.TAG`, and a linked worktree's `.scratch/`, where working-file edits
  are disposable. `saved.json` tracks the 30-day retention. Sweep stages and
  verifies up to three Git recoveries at a time, then publishes them and
  updates `saved.json` serially.
- In plain task and T3 scratch directories, Sweep also saves recognized
  source files, scripts, patches and notes directly at the top level, such
  as `repro.c`, `build.sh` and `issue.md`. It verifies the contents and
  executable bits in a separate `.sources.tar` archive. Sweep streams the
  files and allows up to 256 files and 100 MiB total per scratch directory.
  If the total exceeds the limit, Sweep keeps the workspace and reports the
  total and the largest file. This rule skips hidden files, symlinks,
  subdirectories and roots that are themselves Git checkouts. Keep the
  workspace or move any other artifacts you need before cleanup.
- For scratch checkouts missing `.git/refs`, `sweep auto` first checks
  worktree locks and all file times, including in-place edits, because
  Git cannot report changes yet. It then checks `HEAD`
  and `packed-refs` against the local objects in a temporary Git directory.
  If `HEAD` resolves and `git fsck` finds no errors or unreachable objects,
  Sweep recreates the empty directory, logs the repair and checks every
  checkout as usual. If verification fails, Sweep keeps the workspace and
  reports the affected paths.
- If a repository still owns an outside linked checkout, sweep keeps it and
  shows the checkout's path. The checkout must pass the cleanup checks for
  its own workspace first. The timer drops that exact registration when
  removing the checkout and rechecks the waiting workspace in the same run.
  Manual cleanup removes only the workspaces in its confirmed list. A missing
  T3 checkout no longer blocks cleanup if the registration is unlocked, its
  index matches its surviving branch with no saved conflict stages, and shared
  refs cover its checkout history. Sweep saves the owning repository before
  removing its registration.
- Sweep keeps a parent workspace while it contains another managed workspace.
  The child must be cleaned on its own first so its working-file edits are
  saved, even when it lives in the parent's disposable `.scratch/`.
- Sweep checks candidates in parallel, then rechecks and removes workspaces
  one at a time. It holds the Git worktree lock during removal and unlinks
  subtrees in parallel. It keeps any tree locked, moved, or changed since
  inspection.
  Use `sudo -n` for files owned by another user after a complete scan.
  Unreadable directories block cleanup. Delete a removed
  worktree's branch once the default branch contains it; otherwise forget
  the cleanup record after 60 days (`branches.json`).
- A Cargo Git checkout (`git/checkouts/<dependency>/<commit>` in a tagged
  Cargo home) needs no recovery file, even with incomplete history, while it
  is still on the commit it is named after and has no other branch, tag or
  stash. The bare repositories beside it in `git/db` are saved as usual.
- An empty `.git` file inside a package cache or a `CACHEDIR.TAG` directory is
  a marker, such as uv's `sdists-v9/.git`, and not a checkout. Anywhere else, or
  with contents Git cannot read, it blocks cleanup.
- A linked checkout can outlive its registration, for example when Cargo
  recreates the repository it came from. Git then cannot tell its edits from
  its commits. If the registration is confirmed missing and its repository is
  still readable outside the workspace, Sweep archives all the checkout's files
  in a `.files.tar`, even under a disposable `.scratch/`. It keeps modes and
  symlinks, allows up to 100 MiB, and compares an extracted copy before
  removal. `node_modules`, `CACHEDIR.TAG` directories, nested checkouts and bare
  repositories are left out and logged; the last two get their own checks.
  Only a bare repository's refs and its worktrees' edits are saved, not its
  hooks, config or loose files.
  `sweep restore` checks the archive's checksum and returns the files under
  `files/`, without Git history. Sweep keeps the workspace if the repository is
  missing, unreadable or part of the workspace. The same applies to a T3 or
  OpenCode worktree whose own registration is gone, except that its root
  `.scratch/` stays disposable. Sweep never removes a `~/dev` worktree in that
  state, and reports it only if another repository, such as a moved original,
  still lists it. A `git worktree lock` held in a moved original is not seen.
- Preserve anything sweep cannot verify. Too much unsaved data, a
  broken repository, a nested worktree outside the workspace, or one created
  directly in a bare repository's `worktrees/` folder warrants one
  notification until its state changes. A generated SwiftPM
  checkout with a missing object store can go only if an independent local
  SwiftPM mirror verifies its pin and history, and its index and working
  files match the pin. A change to T3 data shape fails with a notification.
  `$XDG_STATE_HOME/sweep/reported.json`
  tracks notices. The transient `sweep-attention-*` unit keeps actions
  available: Copy puts the list and T3 links on the clipboard; Ask T3
  Code opens a thread in `~/dev/dotfiles` on that host with those links.
  It asks for a read-only diagnosis and a fix that Sweep can apply on future
  runs while preserving any work it cannot verify.
  In Plasma, Minimize keeps the notice in history; Close removes it.
- Check cheap signs of activity first: directory times, Git administrative
  paths (HEAD, reflog), T3 thread activity and OpenCode sessions. Nothing
  else in a Git folder, nested `.git` or a bare repository's linked-worktree
  folder, counts: any `git status`, such as a Git UI opened only to look,
  rewrites the index and with it the folder's time. Times inside package
  caches (`target`, `node_modules`, `.build`, `.cargo`, `.gradle`,
  `.pnpm-store`, or a directory with `CACHEDIR.TAG`) do not count either:
  pruners such as `kache clean` delete there long after the last build.
  Removals are not activity: a folder counts only up to its own creation or
  the newest change among its remaining entries, so a pruned cache or a
  removed checkout leaves its parent's idle time alone. A removal inside a
  subfolder still counts when the parent's last change was also a removal.
  Without creation times, removals count. In-place edits count when Git
  reports the file changed. Walk directories only for
  an idle, clean worktree, while loading T3 state. Cache sizes in
  `sizes.json` until those activity signs change.

## Build directories

- After workspace cleanup, the hourly run deletes Cargo build directories
  (any folder with Cargo's `.rustc_info.json` at its root, outside `.git`,
  `node_modules` and crate sources that Cargo unpacked or vendored) in
  managed workspaces idle for three days. Idle here
  means no file, Git HEAD, T3 thread or OpenCode session changed within that
  time and no T3 thread runs or waits there; the thread need not be settled.
  A held Cargo build lock, or a process with its program, working directory or
  an open file inside, keeps the directory. Sweep restores the holding
  folder's time after deleting, so the workspace's own three idle days
  continue.
- In a workspace that is busy or held, including by `sweep keep`, each build
  directory goes on its own after three days unused: nothing in it was written
  and Cargo did not read a `.rustc_info.json` in it, which every Cargo run does.
  `relatime` can miss reads for up to a day; on a `noatime` filesystem only
  writes count. `--older-than` can lengthen the three days but neither it nor
  `--within` shortens them. Until then the listing shows the workspace's
  reason or date, so the directory can go earlier than listed. To protect a
  build directory, run `sweep keep` on it or on a file inside it.
- `sweep --only builds` lists each build directory with when it goes or why
  it stays; `sweep clean --only builds --older-than 2h` uses a different idle
  time. A build directory inside a workspace that is going itself is not
  listed separately.
- Package caches such as `node_modules` stay: on btrfs they mostly share
  extents with the package store, so deleting them frees little.

## Checkout scratch

Sweep never removes a primary checkout under `~/dev`, but on workstations it
looks at what agents leave in one:

- Nix build links seven days old, as `nix build` registers them, at the
  checkout's root (`result`, `result-*`) or anywhere in its `.scratch/`. Each
  keeps its whole closure from Nix's garbage collection, which uses the same
  seven days. The hourly run removes the link and the next collection frees
  the space, so the listing shows no size. To keep a build, link it elsewhere
  or run `sweep keep` on the `.scratch/` folder it is in.
- Folders directly in the root `.scratch/`, untouched for 30 days. They can
  hold backups that exist nowhere else, so neither the timer nor a plain
  `sweep clean` removes them. `sweep` shows one row per checkout,
  `sweep --only scratch` one per folder, and `sweep clean --only scratch`
  removes them after confirmation; adding other categories leaves them out.
  The workspace checks, saves and holds above apply, except that no T3 thread
  owns such a folder, so a pinned or snoozed one does not hold it. A file
  rewritten in place restarts the 30 days. `sweep keep` on anything in the
  folder outside a worktree holds the whole folder, including worktrees in it,
  and records the folder's path for `sweep unkeep`.
  Outside Git repositories, sweep saves only source, scripts, patches and
  notes at a folder's top level, so the preview names each folder's largest
  file. Loose files in `.scratch/` stay, and a worktree created there follows
  its own three days.

## Desktop Trash and caches

On workstations the hourly run also prunes these; `sweep clean --only
trash,caches --dry-run` previews them. They are skipped on network and
read-only filesystems. Open or hard-linked Bun and Paru files stay in place;
a whole pnpm store or npm cache stays while a process works in it.

- Trash: entries deleted at least seven days ago, by their `.trashinfo`
  deletion date, from the user's XDG Trash and each local drive's
  `.Trash-<uid>` or shared `.Trash/<uid>`. Sweep removes the file, then its
  record and its `directorysizes` line, and refuses entries that cross into
  another filesystem. Files without a record, and records without a usable
  name or date, stay in Trash.
- Bun: regular `@t@/*.pile` staging files older than seven days, which an
  interrupted `bun install` leaves behind.
- Paru: package archives at the top level of each Paru clone, sorted with
  `pacsort` (from Arch's `pacman-contrib`). The newest archive per package and
  architecture and every archive less than seven days old stay. A running
  package build defers this.
- pnpm: whole stores for store versions the installed pnpm no longer uses
  (`v<N>` folders with a `files` folder under `$XDG_DATA_HOME/pnpm/store` or
  `$XDG_CACHE_HOME/pnpm`, other than `pnpm store path`), 30 days after their
  last change. Without a working `pnpm` sweep keeps them all. A project that
  pins an older pnpm keeps that store in use, so it stays while the project
  is active. Stores share files with `node_modules`, so less space comes back
  than the listed size.
- npm: the `_cacache` download cache in the folder `npm config get cache`
  names (`~/.npm` without npm), 30 days after npm last added to it. npm
  refetches what it needs.
