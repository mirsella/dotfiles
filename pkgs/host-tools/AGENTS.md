# Host tools

- Format with the flake's pinned rustfmt (`nix fmt`). Run focused Cargo tests
  for changes to monitoring, backups, or suspend.
- In tests, use `test_support::executable` to create scripts and executables.
  A parallel fork can inherit a write handle from `fs::write` followed by
  chmod, causing `ETXTBSY`.
- Before changing `sweep` or any worktree, retention, or cleanup integration,
  read [Sweep](../../docs/sweep.md). T3's built-in worktree cleanup stays off.
- Fan and Predator operations inherit the constraints in
  [Main](../../hosts/main/AGENTS.md) and [Predator](../../hosts/predator/AGENTS.md),
  including when their implementation is changed in this crate.
