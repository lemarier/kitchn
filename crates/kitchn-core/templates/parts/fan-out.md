## When to fan out

When a step means reading in several places, spawn subagents of your own
(Claude's Agent tool, Codex's spawned agents) for it, and keep working while
they read:

- Fan out reading only: exploring the code, reading logs and CI output,
  summarising a diff, triaging failures one crate or package at a time.
- Never fan out writing: no subagent edits files, commits, or builds or tests
  in this worktree. Builds and tests run one at a time, from you.
- At most {{ subagent_cap }} subagents at once; kitchn sets your agent's limit
  to that.
- Only you run kitchn's commands (`ask`, `tell`, `ping`, `done`, `push` and the
  rest). A subagent reports to you; you decide what goes further.
- Give each one a narrow question and the paths to read, and check what it
  reports before you rely on it.
