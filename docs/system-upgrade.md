# System upgrades

`system_upgrade` runs [`pkgs/system-upgrade`](../pkgs/system-upgrade), which
upgrades Arch packages and everything installed globally outside them. Each run
on a host keeps its log there for 30 days, in
`~/.local/state/system-upgrade/<date>_<time>.log`.

## Fix what an upgrade reported

"My latest upgrade" is the newest log on the host the user is on. Look on the
other hosts too if they name one, or if this host has none.

1. Read the end first: the result of each step, then what needs attention. A log
   without that end was cut short, by a crash or a power loss for example.
2. Then search the whole log for errors and warnings, including those from steps
   that succeeded. Each step's output follows a `── <result> <step>` line, and a
   retried step has one for each attempt.
3. Check that a problem still exists before fixing it. A later run, or the user,
   may have solved it.
4. Fix the cause. If it comes from a file this repository owns, change it here,
   not only on the host.
5. Run the step again, then report what was fixed, what is harmless and what the
   user has to decide.

`system-upgrade` needs a terminal and stays open when a step fails. To run a step
without one, use its command from `STEPS` in
[`steps.rs`](../pkgs/system-upgrade/src/steps.rs), or
`system-upgrade --inside <step>` for `cargo`, `bun` and `npm`. Over SSH, first set
`XDG_DATA_HOME=~/.local/share` and `XDG_CACHE_HOME=~/.cache`, or npm, pnpm and bun
can miss the global packages. For `cargo`, `git error:` in the output is a failure
even with exit code 0.

| Reported | What to do |
| --- | --- |
| Pacman was stopped while installing | Run the `paru -Su <packages>` command from the log before anything else, and before any reboot: the skipped hooks may include the boot image. |
| Config files to merge | Merge each `.pacnew` into its file and keep local settings. Back up both first, check the result with the program's own test, such as `sshd -t`, then delete the `.pacnew`. Update copies in `arch/` and `dotfiles/etc/`. |
| Reboot soon | Tell the user. Don't reboot for them. |
| `local (...) is newer than ...` | Compare the versions. If the mirror is only behind, it is harmless. If repositories number the package differently, it never updates again: check that the offered build isn't older code, then switch to it with `pacman -S <package>`. |
| Packages not in the AUR, orphaned or out of date | List them with a replacement if there is one. Ask before removing any. Hide the warning for one that stays with `NoWarn` in `/etc/paru.conf`. |
