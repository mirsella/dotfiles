---
name: council
description: Get independent feedback in parallel when the user asks for council.
---

Before an audit, address PR comments, fix known issues and run relevant
checks. Skip fixes to code the user wants to replace.

By default, ask both OpenCode reviewers in parallel:

- GPT-6.3 Astra: `openai/gpt-6.3-astra` at `xhigh` with ChatGPT login, never an API key.
- Claude Opus: `claude-agent/opus` at `xhigh` on the Claude subscription.

Honor the user's roster. Report unavailable members rather than switching
models or billing routes. Start one subagent per member and continue it
for later rounds. Start a fresh one, with the full context, previous
findings and your responses, if the scope changed, the member seems
anchored or it can't be continued.
In T3, resolve targets with `orchestrator_capabilities`, start members with
`delegate_task` and continue them with `t3_thread_send` to their
`childThreadId`. This replaces T3's rule that each re-check is a new
`delegate_task`.
For the default roster, set `target.providerInstanceId` to `opencode`
and `target.options.variant` to each reviewer's effort.

Give each member the request and relevant context. Keep feedback read-only,
and tell members to start no subagents.
Summarize useful findings, disagreements and next steps.

## Code reviews

Ask each member for a score out of 10. Tell them to flag code, guards and
tests the change doesn't need, and not to deduct for missing permanent tests
on narrow fixes or UI polish when you give them proof.

Check findings as they arrive, but keep the checkout stable while it's under
review. Fix agreed issues and request a new round with what changed. Stop
when members have no substantive concerns left in scope. With `council N`,
aim for every member to score at least N/10, but once only nits or
out-of-scope concerns remain, stop and report the lower score. If the user
marks a member non-blocking, don't wait for them or record a late score.

Keep the scope tight. Don't add tests or helpers to chase nits or a higher
score. Prove each fix and keep a new test only if it meets the repository's
bar. If review fixes start growing the diff noticeably, stop and check with
the user.

Count one parallel pass as one round. Report scores in the reply. With an
open PR, also record them in its description before the model and harness
line. Update the description rather than commenting. Write `no score` when
a member gives none.

```markdown
## Council review

Rounds: 2

| Delegate | Round 1 | Round 2 |
| --- | --- | --- |
| GPT-6.3 Astra | 7/10 | 9/10 |
| Claude Opus | 8/10 | 9/10 |
```
