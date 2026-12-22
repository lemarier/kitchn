# What's new in kitchn

One section per version, newest first, in plain words: what a sous-chef or a
cook does differently. kitchn is built with this file and, after an update,
tells each sous-chef the sections it has not seen yet. `kitchn changes` prints
them.

## 0.0.1

The first release: kitchn runs a brigade of coding agents (Claude Code, and
Codex if you have it) in Rex on macOS.

- `kitchn setup` sets up your Mac, then `kitchn new` starts a project: a
  sous-chef you talk to, with a live board beside it.
- `kitchn cook` gives each task one owner: an agent in its own tab, worktree
  and branch.
- Questions come to you on the board, and your answer is typed back to the
  agent that asked.
- `kitchn inspect` has another agent check the exact commit, read only;
  `kitchn fix` repairs what it finds.
- `kitchn land` checks every commit, has an agent read the history, runs the
  repository's checks, then pushes.
- `kitchn expedite` reviews pull requests and posts only on your yes;
  `kitchn adopt` takes one on as a task.
- `kitchn research` and `kitchn plan` explore and plan; issues are created
  only once you approve.
- Works with GitHub, GitLab, Azure DevOps and plain git, as one identity per
  project (`kitchn identity`).
- `kitchn remember` and `kitchn context` carry a project's facts into every
  brief.
- Agents share the machine: when it is full, new ones wait and builds slow
  down. `kitchn usage` shows what is left of your plans.
- A failed run says why, and is retried once or brought to you. After Rex
  restarts, the board and the watcher come back.
- `kitchn dishwash` moves finished worktrees to a trash you can restore from,
  only with proof that no work is lost.
- kitchn's logs and records hold no secrets, and only you can read them.
- After an update, each sous-chef is told once what changed; `kitchn changes`
  prints it.
