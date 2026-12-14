---
name: astra-loop
description: Run the bounded Astra review and fix loop when asked for "Astra loop" or "Sol loop", or as part of reviews.
---

Use one independent reviewer per round, even if the parent is already running
Astra. Unless the user specifies otherwise, use GPT-6.3 Astra High through
OpenCode's `openai/gpt-6.3-astra` with ChatGPT login. Honor an explicit
reviewer override throughout the loop. Never fall back to another model
or use an OpenAI API key.

$ARGUMENTS

## Scope and budget

Keep the caller's scope, fix policy and verification rules. For a standalone
review, inspect `git status --short` and identify the requested change against
the PR merge base or the session's starting point. Include owned untracked
files and committed work. Exclude unrelated hunks. Ask if the requested change
cannot be isolated.

Review the whole change once. Spend at most three rounds total, including
rechecks. Extend to five only at the user's request or for a documented open
defect involving security, permissions, data loss or concurrent state. Keep
one ledger of finding IDs, severity, decisions, evidence and usage if reported.

## Each round

In T3, resolve the model with `orchestrator_capabilities` before the first
delegate. Start a fresh `delegate_task` with role `review` each round. The
default `target` is `{"providerInstanceId":"opencode","model":"openai/gpt-6.3-astra","options":{"variant":"high"}}`.
Outside T3, use a fresh subagent with the requested model, effort and login.
If that route is unavailable, report the blocker. Keep the diff stable until
the reviewer finishes. A failed or missing response is not approval.

Give the reviewer the repo, intent, scope, owned diff, relevant context and
check results. On rechecks include the ledger and the delta since the previous
round. Ask it to inspect only changed behavior and unresolved findings then.

> Review read-only. Do not edit, run checks, delegate, commit or post to a PR.
> Check the implementation and callers against the intent. For each concrete
> defect, give a stable ID, severity (blocker, should fix, nit), file:line,
> failing scenario and suggested fix. Flag material verification gaps.
> Mark previous IDs resolved or explain why they remain open. Return APPROVE
> or CHANGES. Nits alone do not block approval.

Verify findings yourself. Fix agreed defects with the smallest sound change.
Ask before substantial fixes. Record evidence for disagreements and decline
out-of-scope suggestions. Complete any required cleanup and affected checks
before the next round. Recheck behavior changes and disputed defects, not
cosmetic edits or declined nits.

## Stop

Approval requires an explicit APPROVE covering the current behavior, no open
defects and no remaining correctness concern of your own. If a disagreement
survives two replies or the budget runs out without approval, stop and report
the unresolved evidence for the user to decide. Do not restart the budget.
Report the model, rounds, verdict and material fixes or disagreements to the
caller. Leave any authorized landing to the caller after approval.
