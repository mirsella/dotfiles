---
name: council
description: Get independent feedback in parallel when the user asks for council.
---

Before an audit, address PR comments, fix known issues and run relevant
checks. Skip fixes to code the user wants to replace.

By default, ask both OpenCode reviewers in parallel:

- GPT-6.3 Astra: `openai/gpt-6.3-astra` at `high` with ChatGPT login, never an API key.
- Claude Opus: `anthropic-grant/claude-opus-5-5` at `xhigh`. OpenCode moves it to
  `claude-agent/opus` by itself when the grant runs out of credit.

Honor the user's roster. Report unavailable members rather than switching
models or billing routes. Start a fresh subagent per member each round.
In T3, resolve targets with `orchestrator_capabilities` and use `delegate_task`.
For the default roster, set `target.providerInstanceId` to `opencode`
and `target.options.variant` to each reviewer's effort.

Give each member the request and relevant context. Keep feedback read-only.
Summarize useful findings, disagreements and next steps.

## Code reviews

Ask each member for a score out of 10. Check findings as they arrive, but
keep the checkout stable while it's under review. Fix agreed issues and
request a fresh round after fixes. Stop when members have no substantive
concerns left in scope. If the user marks a member non-blocking, don't
wait for them or record a late score.

Count one parallel pass as one round. Record actual scores or `no score`
in the PR description before the model and harness line. Update the
description rather than commenting. Without a PR, use the final reply.

```markdown
## Council review

Rounds: 2

| Delegate | Round 1 | Round 2 |
| --- | --- | --- |
| GPT-6.3 Astra | 7/10 | 9/10 |
| Claude Opus | 8/10 | 9/10 |
```
