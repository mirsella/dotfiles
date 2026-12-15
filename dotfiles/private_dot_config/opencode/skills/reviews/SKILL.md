---
name: reviews
description: Review and fix session changes when asked for a code review or as part of finish.
---

$ARGUMENTS

Review the requested scope. By default, cover only this session's changes,
including commits and delegated work.

## Review and fix

Use a fresh read-only reviewer each round. Honor model and effort overrides.
By default, the reviewer matches your own model's vendor:

- Claude: `anthropic-grant/claude-opus-5-5` at `xhigh`. If it fails, report
  why and rerun the round on `claude-agent/opus` at `xhigh`.
- OpenAI: `openai/gpt-6.3-astra` at `medium`.
- Others: your own model and effort.

A wait timeout alone doesn't mean the delegate failed.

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
