---
name: finish
description: "Complete session follow-ups, run a full cleancode pass, review and fix, then land. Use only on an explicit finish request. Argument `settle` is optional."
---

Bring this session's work to a finished state through sequential stages. This
replaces manually invoking recommendations, cleancode, reviews and land. Each
skill owns its procedure; finish owns the order and completion of the stages.
Read each skill in full when its stage begins, rather than loading all of them
up front or substituting a summary of their instructions.

Give cleancode the same scope, attention and completion criteria as a standalone
invocation. Keep the final report short, not the work. Finish each stage before
starting the next; do not run cleanup edits, review and landing concurrently on
the same change. Track stage completion and carry forward the actual diff,
requirements, unresolved findings and verification evidence. If a stage is
interrupted, resume it before advancing. Never mark partial work complete to fit
everything into one response.

$ARGUMENTS

## Steps

1. **Follow-ups first.** Read the recommendations skill. Work out what it would
   list for this session's work, then do it now: everything necessary, and the
   optional items that are small and clearly part of the task. Doing them first
   lets cleanup and review cover the whole change. Leave for the final message
   anything that needs the user's decision (product behavior, a materially
   different design, a broken contract, a data migration), is a large separate
   piece of work, or needs access you lack.
2. **Complete cleancode.** Read the full cleancode skill and execute its complete
   pass over all owned session changes, including committed and delegated work
   and the follow-ups from step 1. Follow its rules for scope, design, delegation
   and verification. Cleanup is complete only after every in-scope component has
   been examined, justified improvements applied and the resulting diff checked.
   Carry its scope, improvements and verification evidence into the next stage.
   No edits needed is a valid result; an abbreviated inspection is not.
3. **Review and fix.** Read the reviews skill and review the completed change,
   then fix findings under its rules. Give the reviewer the requirements, owned
   diff and verification results; let it inspect the code rather than relying on
   the cleanup summary. Keep the reviewed code stable while review runs.

   Within that review loop, apply cleancode to each batch of fixes that adds or
   materially restructures code, including affected callers, before the next
   reviewer round. This also applies inside sol-loop, so its final approval
   covers the cleanup of its fixes. Review material changes since the last round;
   do not restart full cleanup over unchanged code or re-review cosmetic edits.
   Use the reviews skill's existing round budget, including sol-loop when
   applicable; without a specified budget, allow one follow-up review. If it ends
   with an unresolved defect or material unreviewed changes, report the blocker
   and leave the work unlanded. A round limit is not approval.
4. **Verify the final state.** Run only the remaining checks needed after the
   preceding stages. Reuse earlier results that later edits did not invalidate.
   This does not postpone checks needed during cleanup or review to establish
   correctness or satisfy repository rules.

## Landing and settling

After cleanup, review and required verification are complete, read and follow the
land skill. Optional follow-ups do not block landing. Incomplete cleanup,
unresolved correctness findings and required checks that failed or could not run
do block it; report these under Left to do instead of landing unfinished work.

If committing or rebasing requires material edits, cover the affected changes
with cleanup, review and necessary checks before merging or pushing, within the
same review budget. Reuse existing evidence only where those changes and the new
base leave it valid.

With `settle`, then settle the thread only if every included project landed and
nothing important is left to do; otherwise do not settle, and say what is left.
Settle as the very last action, following the land skill's settling rules: no
delegate, subagent or background command may still be running or due to send a
completion notice.

Any other text narrows or adjusts the work.

## Final message

The user runs many threads at once and can miss a follow-up buried in a long
report, so keep this message short and end it the same way every time:

- What this turn changed, in a few sentences, with one `checks:` line and one
  `diff:` line for the whole turn in the format the reviews skill defines.
- The land skill's report for each project, without its closing
  recommendations; the list below replaces them.
- Last, under the heading **Left to do**: every follow-up you did not do, most
  important first, each with the action needed and why you left it. If there are
  none, write "Nothing left to do: this work is complete." Committing, pushing,
  landing and settling are not follow-ups.
