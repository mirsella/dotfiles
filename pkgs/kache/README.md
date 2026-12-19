# Kache packaging

## Current package

`default.nix` selects upstream v2.5.1 (`e3ea9d69`), packaged as
`2.5.1+local-build-id`. Home Manager installs matching frontend, engine, and
Cargo-bin aliases. Earlier packages and patches remain in Git history for
rollback; v2.4.0 reopens a v2.5.1 store, because index generation 17 only adds
columns.

`build-id-telemetry.patch` records an
optional caller-supplied `KACHE_BUILD_ID` in schema 30 event rows.
`kache telemetry build ID --since 2h` selects the exact 32-hex-character ID from
this store's retained events without exposing compiler arguments, cache keys,
environment values or raw diagnostics. Missing tags and separate stores are
coverage gaps, not misses. The patch does not change keys, lookup, scheduling
or retention. v2.5.1 still uses key schema 35; individual upstream key recipes
can change even when the schema stays the same.

`host-memory-pressure.patch` makes Linux compiler admission use the stronger of
host and cgroup memory PSI. The shared cache's scheduler can lower its weighted
limit when other workloads are stalling the host, even if the build's cgroup is
calm. It leaves running compiles alone.

`exec-lease.patch` adds `kache exec [--label NAME] -- CMD...` for heavy tools
that are not rustc, such as wasm-opt and Gradle. The command holds a lease
sized from the peak RSS learned for `exec:NAME`, taken from the slots above the
compile reserve as a test binary's is. It waits at most 30 seconds, like a
daemon compile, then runs without one. Compiles it starts take their own
permits. `kache exec --scheduler-dir` prints the scheduler directory, so a build
with a separate store, such as Mighty Minions' Linux container, can bind-mount
it and share admission. Compiler admission itself is unchanged: incremental
lanes and uncached links stay outside the queue, as upstream has them.

`profile-weights.patch` keys each rustc peak by the crate and its memory
profile: target, crate types, opt-level, LTO, codegen units, debuginfo and
whether it links. A quick build and a fat-LTO release of the same crate then
learn their peaks apart. A profile that has no sample yet starts from the
largest peak the crate has recorded in any profile, kept from its last sample
before this patch and raised by every later one. A new target or a changed
release profile of a crate already measured in a fat-LTO build then starts
from that heavy peak instead of whatever ran last. It can't protect a host's
first heavy build of a crate measured only in quick builds. Dev builds of
workspace crates are incremental and take no permit, so the cautious start
costs them nothing.

`nightly-capped-units.patch` lets nightly Cargo's dependency units share one
entry across lint flags, as stable Cargo's already do. Nightly passes every
dependency `--force-warn=unused_crate_dependencies` with
`--json=unused-externs-silent`; upstream keys every lint flag of a unit with any
`--force-warn`, so `cargo clippy`, `-D warnings` rustflags and plain checks
missed each other's dependency entries. With JSON unused externs on, rustc
never raises that lint: it prints one `unused_extern` record at the forced
level, and silent mode never fails. The patch keys that pair and its own
emission class, and drops the capped lint levels as for stable units. Either
half alone, loud `unused-externs`, or any other forced lint still keys every
flag.

`build-script-executables.patch` caches build-script binaries even with
`cache_executables = false`. Cargo runs them and never hands them to the user,
they are small, and only `build.rs`, build dependencies or the toolchain change
them. While executable caching was on, on Dec 12, build scripts hit 436 times
and missed 20. With it off, compiling them uncached took 7.1k seconds on main
and 4.5k on the laptop over Dec 8-11.

`worktree-seed-backport.patch` brings three upstream fixes for importing
incremental state from another worktree: `27c5f3a0` (configurable
`incremental_seed_max_size`, default 4 GiB), `071f59f7` (up to 128 donor build
directories, build-directory-relative operands, split lint flags) and
`d6e26ba8` (a bound on total donor scans). `seed-clone-budget.patch` then lets
reflinked files spend their own 16 GiB bound, so only independent copies count
against `incremental_seed_max_size`. Upstream charges every file's full size
even when it is cloned, up to `fd47fcbe` (Dec 19), although `071f59f7`'s
commit message describes a 16 GiB clone bound; keep this patch on a rebase
until upstream code has one. Clones need a filesystem that supports reflinks,
such as btrfs or XFS. On others every file counts against the size limit.
Mighty Minions' `libgame_client` test and LLVM units hold 2.6-4.5 GiB of
incremental state. That and the untagged targets below kept every first edit
in a new worktree from importing a donor: 135 seeds on main and 100 on the
laptop found none between Dec 8 and 19, at a median of 197-255 s each.
Upstream's later seed-policy changes (`609a88f4`, `afd54954`, `d1690a2d`) stay
out. `afd54954` also lowers the default size limit to 1 GiB, so set
`incremental_seed_max_size` explicitly when rebasing past it.

Kache offers a worktree as a donor only after a build through Kache has
registered its target directory, and it registers only targets with Cargo's
`CACHEDIR.TAG`. Cargo writes that tag only into a target directory it creates
itself, so a worktree whose `target/` some other tool created first is never a
donor. Mighty Minions' `scripts/seed-assets.sh` writes the tag when it seeds a
new worktree. Worktrees created before that fix were tagged by hand on Dec 19.
With both fixes, the first `libgame_client` edit in a fresh worktree imported a
donor and compiled in 41 s instead of seeding in 252 s (Dec 19, laptop).

Main keeps 300 GiB and the laptop 200 GiB, both with executable caching off and
no remote. On Dec 8-11 at 150 GiB, main recompiled 27k compiler-seconds of
evicted entries and the laptop under 1k. Keep executable caching off: Mighty
Minions test executables are about 2 GB each and relink after any workspace
edit. Enabling it on Dec 12 stored 115 GB of them in one build with no hits,
and the GC that followed evicted 70 GB of reusable entries. There is no local
shadow eviction policy. Compare same-host build lanes with matched inputs;
distinguish Cargo freshness, cache restores, compiler work and waits.
Compiler-time sums are not build wall time.

`bypass_crates` skips the Mighty Minions `mobile` crate: its staticlib entries
took 33 GB on the laptop with 1 hit in 47 builds, for about 6 s of compile each.
The rule lives here because a project `.kache.toml` replaces this file instead
of layering on it.

`kache-observe.timer` captures read-only compressed observations twice daily in
`~/.local/state/kache-observations`. It retains at most 60 snapshots and 512 MiB,
including entry-to-blob mappings, live/shadow eviction observations, binary and
daemon identity, and optional physical cache extents. The observer uses idle
I/O and low CPU priority, with an eight-minute service timeout. If the extent
scan reaches its 45-second deadline, the index snapshot is still published.
Check the journal and coverage during reviews; snapshots alone cannot show
what another policy would have saved.

The November qualification includes an interleaved vanilla/deployed/candidate
warm-build comparison, real Clippy/Cranelift and Git/native-input checks, and
the Nix workspace library/binary suite. The small warm fixture showed no speed
gain. Run integration fixtures with the pinned Cargo and a clean Cargo home;
newer nightly output layouts violate several fixtures' hardcoded paths.
Trusted daemon-execution fixtures also need a compatible host process context.
Both vanilla and the candidate reject that optional path in the agent context;
do not relax the process checks to make those fixtures pass.

## Weekly reuse and disk review

Events carry the package's `KACHE_VERSION`. Group observations by engine
version, host and workload. Target-local build-script launchers can retain an older engine.

Workstations enable `record_sessions` for bounded report and GC history in
`~/.cache/kache/telemetry/`. Compiler events retain the existing eight-day,
512 MiB compressed archive. Check archive coverage and dropped observations
before interpreting a seven-day window; bounds can shorten retained history.

Review expensive misses and their recorded key-field changes, repeated demand
after eviction, duplicate publications, admission waits, hit restore time, and
new versus already-present blob counts and copy/reflink bytes. Use successful ordinary builds separately
from experiments and failures. Session closure is inferred from inactivity and
does not establish complete Cargo command wall time.

For disk comparisons, capture the cache and relevant target directories with
`btrfs filesystem du -s` at both endpoints. Keep exclusive and shared extents
separate from logical output bytes, indexed blob bytes and GC accounting.
Reflinked targets can retain extents after cache eviction. A better hit percentage
alone is not evidence of faster builds or lower physical disk use.

The Nix build runs workspace library/binary tests. Also run the complete
workspace integration/doc suite with the repository's resource guard, a clean
Cargo configuration, wrapper disabled, and its pinned Rust toolchain. Some
fixtures require temporary files on the same filesystem as the built binary.
Validate the resulting Nix binary with isolated real Clippy/Cranelift and
build-script cache-hit fixtures before activation. Do not use the production
cache for intentionally corrupt metadata or missing-directory tests.

Wrapper and daemon must continue to select the same package. The compiler cache
and index schemas stay unchanged. Build-script action and hermetic namespaces
retire older records so they cannot bypass the new input checks. Existing
target-local launchers can still pin an older engine until Cargo rebuilds them.
Rotation archives add optional history which the
older binary will not read; rollback does not require deleting the cache.
The 150 GiB fixed-configuration baseline ended on Dec 12, 2026; compare later
windows against Dec 8-11. A smaller limit is a measured trial, not an
assumption from survivor statistics.

Upstream issues and PRs must not be posted without explicit approval. Recheck
upstream fixes and refresh this patch before changing the pinned source version.
