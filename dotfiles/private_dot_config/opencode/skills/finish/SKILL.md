---
name: finish
description: On explicit request, finish the session in one turn, from follow-ups through landing. Accepts optional settle.
---

$ARGUMENTS

Finish this session's work in one turn. Load and follow each skill in full
when its stage begins. Complete the stages in order, resuming any interrupted
stage before moving on.

1. `recommendations`: Do the necessary follow-ups and small, clearly
   in-scope improvements now. Leave larger projects, decisions only the
   user can make and work blocked by access for the final report.
2. `cleancode`: Run the full standalone pass over all session changes,
   including follow-ups, commits and delegated work.
3. `reviews`: Pass through the user's model, provider, effort and round limit.
   For material fixes or later changes, including during rebase, clean up
   the affected code before rechecking it. Share one review limit through
   landing.
4. Finish any remaining in-scope work you can do before landing or handing
   back. Verify the final state, reusing valid checks. Prove each change
   directly with a before and after repro, repository checks or a run of
   the app. Delete throwaway tests unless they meet the repository's bar.
5. `land`: Land even if optional follow-ups remain. If cleanup is incomplete,
   review couldn't run, correctness is uncertain or a required check hasn't
   passed, leave the work unlanded and report the blocker.

With `settle`, follow `land`'s settling rules as the last action, only if
every project landed and nothing remains, even optional work.

## Final message

Briefly summarize the changes. Give one `checks:` and `diff:` pair for
the whole turn using the `reviews` format, then the `land` report for
each project. Replace its closing recommendations with **Left to do**.

List remaining follow-ups in priority order, with the action and why
you left it. Omit commit, push, landing, settling and deployment logistics.
If none remain, write "Nothing left to do: this work is complete."
