# Kache packaging

## Current package

`default.nix` selects upstream v2.6.1 (`ffef3f17`), packaged as
`2.6.1+local-build-id`. Home Manager installs matching frontend, engine, and
Cargo-bin aliases. Earlier packages and patches remain in Git history for
rollback; v2.6.0 and v2.5.1 reopen a v2.6.1 store, because index generations 18
and 19 only add an index and two columns. After the upgrade from v2.6.0, these
compile once more: integration tests and benchmarks, libraries linked for
another target (`game_shared` for Android and iOS), and C and C++ units with an
absolute path in a define or prefix map. Incremental seeds that v2.6.0 stored
are not imported; the next compile of each unit replaces them.

`build-id-telemetry.patch` records an
optional caller-supplied `KACHE_BUILD_ID` in schema 31 event rows.
`kache telemetry build ID --since 2h` selects the exact 32-hex-character ID from
this store's retained events without exposing compiler arguments, cache keys,
environment values or raw diagnostics. Missing tags and separate stores are
coverage gaps, not misses. The patch does not change keys, lookup, scheduling
or retention. v2.6.1 still uses key schema 35; individual upstream key recipes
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
it and share admission.

`profile-weights.patch` adds the build profile to upstream's per-unit rustc
weights: target, opt-level, LTO, codegen units and debuginfo. A quick build and
a fat-LTO release of the same crate then learn their peaks apart. A unit with no
sample yet starts from the largest peak its crate has recorded, where upstream
takes the latest. It can't protect a host's first heavy build of a crate
measured only in quick builds.

`uncached-permits.patch` makes rustc compiles kept out of the cache on purpose
wait for a memory-weighted permit: tests and executables with `cache_executables
= false`, `bypass_crates`, excluded sources and the incremental force-list.
Upstream already does so for incremental seeds and edits since v2.6.0. These
compiles hold as much memory as cached ones, yet none of the 387
`libgame_client` test compiles on both workstations from Dec 16 to 27 had a
permit, so any number of them could run at once. A permit limits memory, not the
number of builds; a wait ends after 30 minutes at most, and the compile then
runs without one. An edit never lowers its unit's weight.

`small-crates-under-pressure.patch` keeps small compiles going while memory
pressure holds the limit down. Upstream drops the limit to one slot at critical
pressure, so one heavy compile keeps every small one waiting. Now a compile that
weighs at most a sixteenth of the pool may take free slots anyway, up to an
eighth of the pool for all of them together, while an eighth of the memory is
available. On both 32 GB workstations that is 2 GB each and 4 GB together, with
4 GB available. Heavier compiles, tests and `kache exec` wait as before. From
Dec 23 to 30, compiles waited 59 hours in total at critical pressure on main and
7 on the laptop; 84% and 34% of that was for compiles this small. An admission
through it logs `small_lane_slots` in the event's `scheduler_decisions`.

`git-revision-paths.patch` leaves the revision of a git dependency out of the
cache key and the compiled paths. Cargo unpacks each revision into its own
directory, so upstream compiles every package of a repository again whenever
its pin moves. The key holds the package's files and the manifests above it
instead. In the five days to Dec 27, main compiled 289 Bevy revisions for
109.6 hours; 55.4 hours would have been enough. On the laptop, a Bevy-only
project built in 26 s instead of 139 s after a revision that edited
`bevy_render` and `bevy_core_pipeline`, and all 3,042 files matched a build
without the cache byte for byte. A package at the root of its
repository (`bevy` itself), a crate that reads `CARGO_MANIFEST_DIR` through
`env!`, a package Kache cannot read in full, and output that names its checkout
keep the revision. So does a build script's run, because a script need not
declare the files it reads. Only
`branch =` dependencies gain: Cargo gives each `rev =` or `file://` form its own
crate identity. Compiler messages and backtraces show `any` in place of the
revision.

`output-size-limit.patch` skips storing rustc outputs above 1.5 GiB. In
practice that is Mighty Minions' `libgame_client`: from Dec 23 to 30 it took 36%
of the bytes main stored and gave three hits that saved five minutes. In an LRU
replay of that week, the limit cut the recompiles of evicted entries by 50% on
main and 57% on the laptop. Its check and clippy outputs are smaller and stay
cached. A skipped compile keeps its incremental state and logs `skip_reason`
`output-size`.

`cranelift-asm-members.patch` recognizes the `*.rcgu.asm.o` objects Cranelift
adds to an rlib for inline assembly. Upstream takes them for members of a
native library and searches the crate's `-L` directories for their source. For
`game_types` and `aeronet_webrtc` those include `/usr/lib`, where Arch's
unreadable `dbus-daemon-launch-helper` failed the search, so their dev builds
were not stored. From Dec 23 to 30 that cost 790 compiler seconds on main and
398 on the laptop.

`build-script-executables.patch` caches build-script binaries even with
`cache_executables = false`. Cargo runs them and never hands them to the user,
they are small, and only `build.rs`, build dependencies or the toolchain change
them. While executable caching was on, on Dec 12, build scripts hit 436 times
and missed 20. With it off, compiling them uncached took 7.1k seconds on main
and 4.5k on the laptop over Dec 8-11.

The configuration raises `incremental_seed_max_size` to 16 GiB: upstream counts
every imported file in full, even when the filesystem clones it, and kept it
that way when it reviewed a separate clone bound (kunobi-ninja/kache#2129). An
import between worktrees on one btrfs filesystem writes almost no data. Mighty
Minions' `libgame_client` test and LLVM units hold 2.6-4.5 GiB of incremental
state. A smaller limit and the untagged targets below kept every first edit in a
new worktree from importing a donor: 135 seeds on main and 100 on the laptop
found none between Dec 8 and 19, at a median of 197-255 s each.

Kache offers a worktree as a donor only after a build through Kache has
registered its target directory, and it registers only targets with Cargo's
`CACHEDIR.TAG`. Cargo writes that tag only into a target directory it creates
itself, so a worktree whose `target/` some other tool created first is never a
donor. Mighty Minions' `scripts/seed-assets.sh` writes the tag when it seeds a
new worktree. With both fixes, the first `libgame_client` edit in a fresh
worktree imported a donor and compiled in 41 s instead of seeding in 252 s
(Dec 19, laptop).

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

On v2.6.0, with and without these patches, five upstream tests fail on the
laptop: `evicted_pages_are_read_back` (needs a `/tmp` on disk),
`a_second_invocation_does_not_run_rustdoc_again` (passes alone),
`trusted_linux_frontend_keeps_native_children_and_reports_execution_separately`,
`killing_a_client_stops_its_native_compiler` and
`native_clang_cl_restores_objects_and_runs_through_a_warm_daemon`. The patched
v2.6.1 fails the same ones, except that the rustdoc test passed. Any other
failure is new.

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

Wrapper and daemon must continue to select the same package. Existing
target-local launchers can still pin an older engine until Cargo rebuilds them.
Rollback does not require deleting the cache.
The 150 GiB fixed-configuration baseline ended on Dec 12, 2026; compare later
windows against Dec 8-11. A smaller limit is a measured trial, not an
assumption from survivor statistics.

Upstream issues and PRs must not be posted without explicit approval. Recheck
upstream fixes and refresh this patch before changing the pinned source version.
