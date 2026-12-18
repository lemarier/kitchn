---
title: Project status
description: What kitchn does today and what is being ported.
---

kitchn is early and changes quickly. It was rebuilt to run on Rex: the agents
work in Rex terminal tabs beside you instead of on a separate orchestrator.
It runs on macOS with Rex today, and you build it from source; there is no
crates.io release yet.

## Working today

- `kitchn setup` and `kitchn config`: settings in `~/.kitchn-rex/config.json`,
  a check of the tools, and the Rex palette after you agree.
- `kitchn boot`: a sous-chef and live board per repository, or one for a
  folder of repositories run as a workspace.
- Code hosts: GitHub (`gh`), GitLab (`glab`, gitlab.com or self-hosted), Azure
  DevOps (`az`), or none, with written tasks only.
- Cooks: a worktree, branch, brief and tab per task, from an issue or your
  words.
- Inspections by the other agent, read only, and fix rounds from inspections,
  reviews, pull request threads or your note.
- Questions from cooks to the sous-chef to you, answered on the board or in
  the sous-chef's tab.
- The watcher, heartbeat and watchdog: events delivered to the sous-chef,
  quiet cooks asked for a status, long-running processes reported.
- Disk upkeep: free space, build output per cook, and cleaning `target/` from
  idle worktrees.

[The CLI reference](/docs/reference/cli/) lists every command.

## Being ported

Six commands from the earlier version are being ported to Rex now:

- `expedite`: an independent review of a pull request at its exact head.
- `verdict`: the review at a pull request's live head.
- `research`: read-only research on a question.
- `plan`: a plan turned into issues, after your approval.
- `issue`: create or draft an issue, after your approval.
- `dishwash`: release finished tasks' worktrees, only with proof.

[Open issues](https://github.com/lemarier/kitchn/issues) list the rest.
