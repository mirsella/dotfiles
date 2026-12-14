---
name: reviews
description: Review and fix session changes when asked for a code review or as part of finish.
---

$ARGUMENTS

Review the requested scope. By default, cover only this session's changes,
including commits and delegated work.

## Review and fix

Use a fresh read-only reviewer each round. Honor model and effort overrides.
In T3, use `delegate_task` with role `review` and the effort in
`target.options.variant`. Both targets below use `opencode`:

- Default: `openai/gpt-6.3-astra` at `medium` via ChatGPT login.
- Only on request: `grant` selects `anthropic-grant/claude-opus-5-5` at `xhigh`.

If `anthropic-grant` runs out of credit or otherwise fails, report why and
switch to the matching `claude-agent` model (`opus`, `sonnet` or `haiku`)
for the rest of the review. Keep the effort and retry the same round once.
Resume the reviewer where supported. In T3, replace a failed delegate with
a fresh `delegate_task` carrying the brief and findings so far. A wait
timeout alone doesn't mean the delegate failed.

Give the reviewer the intent, diff and check results. Ask them to inspect
the code and its callers for concrete regressions. Verify findings yourself,
fix defects at their source and skip nits. Reuse valid results and run
focused checks for fixes plus any checks the repository requires.

## Rounds

Stop when the work looks sound. A requested count is the maximum, including
the first review. Without a limit, aim for three rounds or fewer and go up
to six only if substantive defects keep surfacing.

Decide whether to recheck without asking the user. Focus rechecks on
behavior changes and open issues. Verify small, clear fixes yourself. Ask
only about decisions that need the user's judgment. If correctness remains
uncertain, explain why and leave the work unlanded.

## Report

`checks:` What you verified, reused or couldn't check.
`diff: Total <counts> | Code <counts> | Tests <counts>`

Keep these lines together. Count only your edits this turn, including
inline tests and fixtures under Tests. Use `+/-net (+added/-deleted)`
with only the net numbers bold.
