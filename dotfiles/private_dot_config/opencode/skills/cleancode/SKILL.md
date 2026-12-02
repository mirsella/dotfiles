---
name: cleancode
description: Aggressively refactor recently touched code for simplicity, locality, robustness, and runtime efficiency. Use when the user asks to clean up, simplify, or refactor code touched in this session.
---

Aggressively improve all code this session touched, including committed changes
and delegated work. Follow any explicit scope the user gives. Refactor related
supporting code when it completes a worthwhile improvement. Preserve other
contributors' work.

Preserve intended behavior, not existing structure. Change module boundaries,
helper layers, APIs, data shapes, names, and call patterns when that improves the
code. Apply worthwhile improvements rather than merely suggesting them or stopping
at cosmetics. A coherent local refactor is better than a minimal patch that leaves
the design awkward. Do not churn equivalent code for stylistic preference.

$ARGUMENTS

## Run a complete pass

Use this same procedure and quality standard whether invoked directly or by
another skill such as finish. Complete cleanup as its own stage before review or
landing. A short final report does not mean a short cleanup. Do not abbreviate
the pass because other stages remain. Cleanup during implementation does not
replace this requested pass.

1. Establish the full scope from the task, session commits and owned working-tree
   changes, including untracked files. Do not use only the last commit or the
   current unstaged diff. Preserve unrelated work and exclude hunks whose
   ownership is unclear.
2. Read the affected code in context, including callers, canonical APIs and
   relevant tests. Establish the intended behavior, supported contracts and
   meaningful performance constraints before deciding what can disappear.
3. Apply the design and implementation rules below across every in-scope
   component. Track what remains to inspect so the first useful simplification
   does not become the stopping point. Follow related code as far as needed to
   complete a coherent improvement, without turning this into a repository-wide
   rewrite.
4. Re-read the complete resulting diff and affected design. Check for missed
   callers, duplicated rules, obsolete structure and complexity merely moved
   elsewhere. Finish the verification below before calling the pass complete.
   Leave code unchanged where no worthwhile improvement is justified.

Do the pass yourself when you hold the relevant context. If a dedicated worker
would help, give it the full skill, requirements, owned scope, relevant commits
and verification evidence. Use the same model and reasoning effort as the main
agent when available, unless the user chose otherwise; do not treat cleanup as
routine work for a cheaper worker. If that cannot be arranged, keep the full
pass in the main agent. Give one agent ownership of cleanup edits and wait for
completion before dependent review or landing. If context runs short, preserve
the scope, decisions and remaining coverage for continuation rather than
silently narrowing the pass.

## Simplicity and design

- Prefer fewer concepts, fewer moving parts, and direct, concrete, idiomatic code.
  Correctness, robustness, and meaningful efficiency matter more than cosmetic
  simplicity or saving implementation effort.
- Subtract before adding. Before building another helper, type, guard or option,
  look for code the change makes unnecessary and remove it first where the
  intermediate state remains correct. Actively look for entire branches,
  stored fields, conversions, parameters, and layers that can disappear rather
  than merely shortening their implementation. Judge the complete solution,
  including callers, supporting code, dependencies, configuration, and runtime
  costs. Moving complexity elsewhere is not simplification. Less code is better
  when it preserves clarity, robustness, and meaningful performance. A shorter
  implementation that adds a dependency and its integration code is not
  automatically simpler. Do not hand-roll substantial functionality merely to
  avoid a suitable dependency.
- Reconsider the affected design from first principles. Ask what you would build
  if the current requirements had been known from the start. Separate required
  outcomes from assumptions inherited from the implementation. If persisted
  state, versioning, caches, background work, protocol fields or configuration
  are unnecessary in that design, remove them. Plan the coherent result, then
  implement it in manageable steps and update affected callers, types, tests,
  docs and examples. Ask first when this would change behavior the user chose;
  an implementation redesign does not itself require a product decision.
- Fix underlying design problems instead of adding hacks, local workarounds,
  monkey patches, hidden second implementations, or layers of patches. Rewrite
  awkward control flow, collapse layers, merge fragmented logic, remove redundant
  state, and delete dead code.
- Use abstractions, generics, traits, combinators, and helpers when they reduce
  conceptual load, remove meaningful duplication, encode an invariant, clarify
  call sites, or provide useful performance. Keep them locally understandable.
- Concise code, readable one-liners, and local cleverness are welcome when their
  meaning is obvious and they do not combine unrelated effects. Avoid nonlocal
  magic and code that is compact only because it is harder to read.
- When branches differ only in a value or small decision, choose that value once
  and share the common operation instead of repeating the surrounding sequence.
  For example, choose the timeout first, then share request construction and error
  handling. Use early returns to remove unnecessary nesting. Keep genuinely
  different behaviors explicit rather than forcing them through a flag-heavy
  shared helper.
- Let names and structure explain straightforward operations. Remove comments
  that merely narrate the code, stale explanations, and redundant section labels.
  Keep useful API documentation and explanations of intent, invariants, surprising
  constraints, and performance-sensitive choices.

## Locality

- Keep behavior, state, validation, and side effects close together. Minimize the
  files, modules, traits, plugins, hooks, services, and callbacks a reader must
  follow to understand one behavior.
- Put behavior where the domain concept naturally belongs, not automatically on
  whichever type stores the data. Move it across type or module boundaries when
  the new owner is more appropriate.
- Inline pointless wrappers. Inline or merge single-use helpers, modules, traits,
  plugins, and layers unless separation improves readability, protects an
  invariant, or provides useful performance. Examples include a factory that
  merely forwards to one constructor or a trait that adds no useful contract
  or substitution point.
- If a helper belongs to one function, prefer keeping it inside that function as
  a local closure or local function. If it is called only once, prefer inlining
  it entirely unless extraction makes the code clearly easier to read. Neither
  approach should duplicate an existing domain rule.
- Prefer clear ownership and direct data flow over machinery introduced to work
  around an awkward design. Look for opportunities to borrow for temporary access,
  move when transferring ownership, and keep mutation with its owner instead of
  adding clones, shared ownership, locks, or interior mutability without a real
  need.

## Canonical rules and APIs

- Before simplifying custom machinery, consider whether an existing capability
  can replace it entirely. Prefer repository APIs, standard-library operations,
  native platform features, and existing dependencies when they satisfy the
  behavior and performance requirements. Use the capability directly instead of
  building a new wrapper around it without a concrete benefit.
- Reuse existing domain APIs instead of re-deriving classification, validation,
  parsing, pricing, authorization, or state-transition rules. Even a slightly
  inconvenient method is better than rebuilding its internals. Prefer one named
  canonical implementation, not an existing method plus a local reconstruction.
- Never introduce a local closure that reimplements part of an existing trait
  method, enum method, parser, classifier, validator, or policy function. Locality
  means making the canonical rule easy to find, not copying it into callers.
- Avoid preflight checks that inspect a callee's internals or revalidate invariants
  its API owns. If the caller cannot handle failure differently and the callee
  already validates, logs, or errors appropriately, call it directly instead of
  checking `is_none`, `is_err`, type shape, capability flags, or optional subfields
  first.
- Validate locally for domain-specific recovery, a better typed error, preventing
  an invalid side effect, or avoiding substantial unnecessary work. Reuse canonical
  predicates rather than rebuilding the rule. Remove redundant internal checks,
  not validation at trust boundaries.
- A little incidental duplication is better than a bad abstraction. Duplicated
  domain policy is a different problem.

## Robustness and errors

- If two attempted fixes rely on the same assumption and fail the same check,
  stop patching around it. State the shared assumption and test it with an
  observation that distinguishes whether it is true. Compare where the failures
  occur, not just their size. Use the evidence to fix the cause before another
  patch. Do not weaken the required behavior or the check to make it pass.
- Prefer types, schemas, explicit validation, and clear invariants that make
  invalid states impossible or obvious. Avoid fragile invariants, hidden coupling,
  untracked temporary behavior, and code that handles only the current narrow
  case while pretending to be general.
- Choose data representations that remove bookkeeping and special cases. Prefer
  one meaningful state over mutually exclusive booleans such as `is_loading`,
  `is_ready`, and `has_failed`, and `Option<T>` over a separate presence flag plus
  a placeholder value. Derive cheap facts from their source instead of storing
  and synchronizing them. Keep cached or denormalized data when it avoids
  meaningful work.
- When something "shouldn't happen", do not silently continue. Return typed errors
  or explicit failure states in core logic. At side-effect boundaries, log
  `warn`/`error` when dropping, skipping, retrying, or recovering from unexpected
  input, without double-logging.
- Preserve useful diagnostics and deliberate recovery. Do not hide failures behind
  broad catch-alls, permissive parsing, silent fallbacks, or hidden alternative
  paths merely to make errors disappear.

## Delete obsolete structure

Remove stale compatibility code, migration shims, fallback adapters, parallel
legacy implementations, redundant configuration, dead branches, and unnecessary
indirection when they serve no supported requirement. Establish that from the
task, repository policy and actual callers; do not assume every project is
greenfield. Update affected callers instead of keeping obsolete APIs. Required
temporary compatibility should be minimal, local, and tied to a clear deletion
condition. Deliberate recovery, supported platform implementations, and useful
performance fast paths are not obsolete compatibility.

Remove flexibility that serves no current purpose: unused parameters, mode flags
that never vary, configuration objects for fixed decisions, and extension points for
hypothetical implementations. Express the actual supported behavior directly
instead of maintaining a framework around it.

Prefer deletion and reuse over adding helpers, types, protocol shapes, or
configuration. Reduce net added code where practical, but do not chase a negative
diff or shrink code by hiding errors, removing useful diagnostics, or making
control flow denser.

## Performance and efficiency

Actively improve efficiency by doing less work. Prefer better algorithms and
eliminate unnecessary allocations, cloning, copies, repeated computation or
traversal, I/O, and synchronization. Consider the relevant workload, input sizes,
call frequency, ownership, and both runtime and memory costs.

Keep data in a useful representation. Remove unnecessary round trips through
strings or serialization, conversions between equivalent internal structs, and
temporary collections that only feed the next operation. Convert at meaningful
boundaries and materialize data when it provides a real benefit.

Keep modest local complexity when it buys meaningful performance. Do not replace
`SmallVec` with `Vec` merely because it looks simpler when that gives up useful
allocation behavior. Apply the same judgment to buffer reuse, caching, batching,
and data layout. Simplify around useful optimizations rather than deleting them.
Remove unnecessary specialization when justified; do not add machinery for
speculative gains or trade a substantial performance benefit for cosmetic cleanup.

## Finish

Review the completed cleanup and reuse existing verification where it still
applies. Obvious nonbehavioral cleanup usually needs only review and formatting
of touched code. For substantial refactors, follow repository requirements and
run one final scoped compilation check; do not automatically stack Clippy,
builds, and tests. Use focused tests for changed behavior, test edits, or a named
failure mode that review cannot resolve. Measure consequential performance
tradeoffs when evidence is needed. Do not repeat checks after each patch or run
a release gate merely to finish cleanup.

Briefly report the scope examined, meaningful improvements and any remaining
blocker. A complete inspection can legitimately produce no edits. Do not claim
a full pass if any in-scope component remains unexamined.
Report performed checks, reused results, or review-only verification in a single
line: "checks: ". State any remaining verification gap. When another skill owns
the final report, return this evidence to it instead of printing duplicate reports.

Without jumping a line, briefly report improvement with one line: `diff: Total <counts> | Code <counts> | Tests <counts>`.
Counts are `+/-net (+added/-deleted)`, with only net numbers bold. Count only your
edits in this turn; Tests includes inline tests and fixtures, Code everything else.
