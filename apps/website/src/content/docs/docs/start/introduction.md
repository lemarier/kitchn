---
title: Introduction
description: What kitchn is, how it works on Rex, and what it never does on its own.
---

kitchn is in development and changes quickly. One command installs the latest
release on macOS, or you can build it from source. See
[Install](/docs/start/install/).

kitchn turns your coding agents into a brigade. Each task goes to one cook
with its own worktree and branch, the other agent checks the result read only,
and nothing leaves your machine until you say yes to that one action.

The agents (Claude Code, and Codex for second opinions) run in
Rex terminal tabs beside you. kitchn works with GitHub, GitLab and Azure
DevOps, and with plain git repositories that have no code host.

## How it works

Each repository you start with `kitchn new` gets a **sous-chef**: an agent
(Claude Code unless you choose Codex) in its own Rex tab, with a live
**board** above it. You tell the sous-chef what you want, or press `n` on
the board. It starts a **cook** per task: a fresh
worktree on a new branch and an agent in its own tab, briefed with the issue
or your words.

When a cook has a question, it asks the sous-chef with `kitchn ask`. What
the sous-chef can't answer lands on the board's Questions view for you.
Finished work is inspected by the other agent, read only, before anything is
pushed; `kitchn land` then pushes a reviewed branch through fixed checks. The
watcher keeps the board current, delivers inspections to their cooks, and closes tabs that
are done.

A folder of several checkouts starts as one **workspace**: one sous-chef and
board, with cooks in whichever repository a task names. See
[Code hosts and workspaces](/docs/guides/code-hosts/).

## What stays true

- **Nothing happens because you installed it.** Installing kitchn starts no
  agent. `kitchn new` starts the sous-chef, and it asks before every launch.
- **Every outward action needs your yes.** Push, pull request, comment, label
  or cleanup: the sous-chef names the exact action and asks. A yes covers that
  one action, never the next. The sous-chef never merges: that stays with
  you.
- **Approvals cover one commit.** When a pull request's head moves, earlier
  reviews no longer count.
- **One writer per branch.** A cook never shares a branch with another.
- **Cleanup only with proof.** Worktrees with unpushed work are kept; you
  decide on them.
- **Missing evidence counts as failure.** A cook that ended without a report
  failed; a check nobody saw did not pass.

[Authority](/docs/concepts/authority/) explains how these are enforced.

## Where things live

kitchn keeps its state in `~/.kitchn-rex/`: your settings in `config.json`,
each task's brief and result, the project's memory and context, and the
cooks' worktrees. Nothing is written into your repository's main checkout;
cooks work in their own worktrees and commit on their own branches.

## Next

- [Install](/docs/start/install/) kitchn and what it needs.
- [Your first kitchen](/docs/start/quickstart/): set up, start kitchn in a
  repository, cook, inspect and land.
- [The brigade](/docs/concepts/roles/): who does what.
