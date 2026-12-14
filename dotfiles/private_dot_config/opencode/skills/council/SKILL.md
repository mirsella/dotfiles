---
name: council
description: Trigger this if the user says 'council'.
---

# Council

Before an audit, address outstanding PR comments, fix known issues, and run
relevant checks. Give council the updated implementation; do not defer known
fixes until reviews return. If the user wants to discard the implementation
and explore new ideas, skip fixes to code being replaced.

By default, ask both of these OpenCode reviewers in parallel at High:

- GPT-6.3 Astra: `openai/gpt-6.3-astra` with ChatGPT login, never an API key.
- Claude Opus 5.5: `anthropic-grant/claude-opus-5-5` on Claude Platform credit.

Use the user's roster instead if specified. In T3 Code, resolve the targets
with `orchestrator_capabilities`. Start a fresh `delegate_task` per member
each round. For the defaults set `target.providerInstanceId` to `opencode`
and `target.options` to `{"variant":"high"}`. Elsewhere, use a subagent per member
with the same model, effort and credentials. Report unavailable members
instead of substituting another model or billing route.

Give each delegate the request and relevant context. For review or feedback,
keep their work read-only. Collect their responses and summarize the useful
findings, disagreements, and recommended next steps.

Do not wait idle. When a result arrives, check its findings against the code
at once and decide what to fix while any other delegates run. Do not edit
files while a delegate still reviews the same checkout. If the user's
instructions mark a delegate as non-blocking, do not wait for it; treat a
late result as feedback and do not record its score.

For a code review, ask each delegate for a score out of 10.
Count each full review pass as one round.
A fresh review after fixes starts a new round.

If the work ends in a pull request, put the results in the PR description.
Put this section before the model and harness line at the end:

```markdown
## Council review

Rounds: 2

| Delegate | Round 1 | Round 2 |
| --- | --- | --- |
| GPT-6.3 Astra | 7/10 | 9/10 |
| Claude Opus 5.5 | 8/10 | 9/10 |
```

If a delegate gives no score, write `no score`. Do not invent one.
If the PR is open, edit the description. Do not post a comment for this.
If there is no PR, put the same results in the final reply only.

If you agree with their recommendations, make the changes and request a fresh
review after. Continue this process until all delegates are satisfied with the
outcome.

Do not let repeated reviews result in scope creep. It is your job to fight to
keep scope limited.
