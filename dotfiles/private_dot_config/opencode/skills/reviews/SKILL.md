---
name: reviews
description: Review and fix session changes when asked for a code review or as part of finish.
---

$ARGUMENTS

Review the requested scope. By default, cover only this session's changes,
including commits and delegated work.

## Review and fix

Use one read-only reviewer for the first review and its rechecks. Honor
model and effort overrides.
By default, the reviewer matches your own model's vendor:

- Claude: your own subagent on the Claude subscription, `claude-agent/opus`
  at `xhigh` in OpenCode.
- OpenAI: `openai/gpt-6.3-astra` at `medium`.
- Others: your own model and effort.

Use `anthropic-grant` only when the user asks for the grant in this session:
`anthropic-grant/claude-opus-5-6` at `xhigh`. If it fails, report why and
rerun the round on the Claude default.

A wait timeout alone doesn't mean the delegate failed.

Give the reviewer the intent, out-of-scope areas, check results and the
diff, telling them to read untracked files too and start no subagents.
Ask them to:

- Inspect the code and its callers for concrete regressions, skipping style
  unless it hides a bug.
- Flag code, guards and tests the intent doesn't need, and say whether to
  delete, trim or fold them.
- Ask for a new test only when they can name the realistic regression it
  would catch and why existing checks miss it.
- Return `APPROVE` or `CHANGES`, then findings with stable IDs, each marked
  `blocker` (intended case broken), `should` (a real bug callers will hit)
  or `nit`.

Verify each finding and its severity yourself. Rare cases, other paths and
bare requests for tests are nits whatever their label. Skip nits. Dispute
wrong findings with evidence. Fix real defects at their source with the
smallest change, preferring to delete or narrow code over adding helpers,
caches or options. Prove each fix with a repro, a throwaway test or a
runtime check, and keep a new test only if it meets the repository's bar.
Reuse valid results and run focused checks for fixes plus any checks the
repository requires. If review fixes start growing the diff noticeably,
stop and check with the user.

## Rounds

Stop when, by your own severity check, no `blocker` or `should` remains
open and you have no concern of your own. A requested count is the
maximum, including the first review. Without a limit, aim for three rounds
or fewer and go up to six only if substantive defects keep surfacing.

Decide whether to recheck without asking the user. Skip a recheck when the
last round returned only nits or your fixes only touched docs, comments,
formatting or redundant tests. Verify small, clear fixes yourself. Send a
recheck to the same reviewer: continue a `delegate_task` reviewer with
`t3_thread_send` to its `childThreadId`, or resume a native subagent. This
replaces T3's rule that each re-check is a new `delegate_task`. Give a
recheck what you fixed or disputed and the diff since that round. Start a
fresh reviewer when the scope changed, the reviewer seems anchored or it
can't be continued, and give it the full brief and diff, the previous
findings and your responses. Ask the reviewer to focus on
changed code and open findings and to mark each earlier ID `resolved` or
`still open`.

Reaching the round limit is not approval. If a `blocker` or `should` you
couldn't refute stays open or correctness remains uncertain, give both
sides in a few lines, leave the work unlanded and let the user decide. Ask
only about decisions that need the user's judgment.

## Report

`checks:` What you verified, reused or couldn't check.
`diff: Total <counts> | Code <counts> | Tests <counts>`

Keep these lines together. Count only your edits this turn, including
inline tests and fixtures under Tests. Use `+/-net (+added/-deleted)`
with only the net numbers bold.
