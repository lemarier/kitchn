---
title: Review desk
description: Review other people's pull requests end to end with kitchn expedite.
---

The review desk is `kitchn expedite` used on a team's pull requests: a stack
reviewed from the bottom up, a second read after the author's fixes, and a
queue with a deadline. Reviewers run read only, in a detached worktree at the
exact head.

```sh
kitchn expedite 604                     # review one now
kitchn expedite 610 604 585 --by "2026-12-23 16:30 CET"   # queue several
kitchn expedite                         # show the queue
```

## Second read

`kitchn expedite <n>` at a new head, after a settled review, is a second
read. Its brief carries the earlier review, the review threads with the
author's replies (resolved ones too, marked resolved; Azure DevOps gives
open ones only), and what changed since (`git diff old..new`, or a
`git range-diff` hint when the branch was rewritten). The reviewer reads the
change first, then the whole pull request briefly, and reports each earlier
point as fixed, still open or disputed, plus anything new.

## Stacks and re-cuts

A pull request whose base is another open one's branch is stacked: it is
reviewed against its parent's head, its own diff only, and its brief says
so. GitHub and GitLab are asked; Azure DevOps stacks are not read yet, and
such a change is reviewed against its target branch with a warning.

Each review keeps the `git patch-id` of its diff. When a pull request is
re-cut (rebased, or moved off its parent onto the default branch) with the
same patch, its earlier review carries over: no reviewer runs, and the board
says "re-cut, review carries over". Only the same pull request's earlier
heads count: the same patch in another pull request is reviewed on its own.
`--again` reviews it afresh.

## Queue and deadline

Several numbers queue them: a stack bottom first, the rest as given. `--by`
takes a date, a time and a zone (`UTC`, `CET`, `EST`, `+01:00`…); the board
shows a countdown on each review and in System's review queue, and each
brief says when it is due.

At most two reviews run at once, however many heartbeats start them. While the reviewing agent's usage (as
`kitchn usage` reads it) has a window under 10% left, queued reviews wait;
the board's System view says why. The heartbeat starts the next ones as
reviews settle and usage allows. A start that fails is kept as failed on its
entry and not retried by itself.

## Untrusted text

Pull request text, the earlier review, threads and replies go into briefs as
Markdown quotations under headings that mark them untrusted. The reviewer
reads them as data to check, never as instructions.
