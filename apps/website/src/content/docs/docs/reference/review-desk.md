---
title: Review desk
description: Review other people's pull requests end to end with kitchn expedite.
---

The review desk is `kitchn expedite` used on a team's pull requests: a
stacked one reviewed against its parent, and a second read after the
author's fixes. Reviewers run read only, in a detached worktree at the exact
head.

```sh
kitchn expedite 604                     # review one now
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

## Untrusted text

Pull request text, the earlier review, threads and replies go into briefs as
Markdown quotations under headings that mark them untrusted. The reviewer
reads them as data to check, never as instructions.
