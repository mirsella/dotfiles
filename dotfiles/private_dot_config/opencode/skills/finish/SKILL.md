---
name: finish
description: Finish the session in one turn. Do follow-ups, run a full cleancode pass, review and fix, then land. Use only on explicit request. Accepts optional settle.
---

Bring this session's work to a finished state in one turn. This replaces
running the recommendations, cleancode and reviews skills one after another and
answering "do all" between them. Read and follow each skill in full when its
stage begins.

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

4. **Repeat only when warranted.** Apply cleancode to each batch of fixes that
   adds or materially restructures code, including affected callers. If the
   fixes changed behavior in a non-trivial way and the review budget allows,
   have those changes reviewed once more. Follow the sol-loop round budget and
   approval rules when it applies.

   Review material changes since the last round. Do not restart full cleanup
   over unchanged code or re-review cosmetic edits.

   If a delegated review leaves a small, well-understood fix and no further
   round is warranted or available, apply it, clean it up as needed, review the
   final diff yourself, and run the affected checks. Say what you reviewed
   yourself. Leave the work unlanded if required independent approval is missing
   or correctness is still uncertain.
5. **Verify the final state.** Run only the remaining checks needed after the
   preceding stages. Reuse earlier results that later edits did not invalidate.
   This does not postpone checks needed during cleanup or review to establish
   correctness or satisfy repository rules.

   Before landing or handing back, check each item you plan to report under
   **Left to do**. Complete the in-scope work you have the access and
   authorization to do now. Apply the same cleanup, review and verification
   rules to any resulting changes.

## Landing and settling

After the steps, follow the land skill even if optional follow-ups are left.
If cleanup is incomplete, a correctness finding remains unresolved, or a
required check failed or could not run, leave the work unlanded and report the
blocker under **Left to do**.

If committing or rebasing requires material edits, cover the affected changes
with cleanup, review and necessary checks before merging or pushing. Reuse
existing evidence only where those changes and the new base leave it valid.

With `settle`, settle the thread only after every included project has landed
and there is nothing to report under **Left to do**, including optional
recommendations.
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
  landing, settling and deploying, including deploy order or timing, are not
  follow-ups.
