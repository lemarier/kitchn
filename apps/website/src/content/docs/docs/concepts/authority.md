---
title: Authority
description: What each station may do on its own, and what always waits for the owner's yes.
---

kitchn separates doing the work from being allowed to send it anywhere.
Installing kitchn, starting it in a repository or opening a station grants nothing.

## One yes, one action

Every outward action needs the owner's yes: push, pull or merge request,
comment, label, issue, and cleanup that removes work. The sous-chef names the
exact action and asks. Merging is not on that list: no station merges, even
with a yes. You merge. A yes covers that one action, never the next
one and never a kind of action.

The sous-chef asks on the board with `kitchn ask`, and says what a yes would do
with `--action` (`push`, `pr`, `restart`, `cleanup` or `decision`). For a push
or a pull request, the board shows the commits and files that would go out.
You can answer on the board's Questions view or in the sous-chef's tab;
either way the answer is recorded, and a question is answered once. See
[Questions](/docs/guides/questions/).

On GitHub, `kitchn push`, `kitchn pr open`, `kitchn comment` and the
sous-chef's `kitchn issue new` ask with their own `--ask`. Your yes is then
tied to that exact change: the project, account, repository, task, branch,
commit and text. kitchn refuses anything else, uses it once, and says so when
it cannot tell whether the change went out. A comment is approved only on the
board or in your own terminal: the sous-chef cannot hand on that answer. See
[`kitchn push`](/docs/reference/cli/#kitchn-push).

## What each station may do

| Station | On its own | Only with your yes | Never |
| --- | --- | --- | --- |
| Sous-chef | Read the repository, its issues and pull requests; check status, inspect, start fix rounds, deliver inspections, tidy; answer questions its journal covers; message cooks with `kitchn tell`; stop one runaway process a task launched. | Start a cook. Push, open pull requests, comment, label, create issues. Confirm cleanup, or lift a worktree's protection. | Edit files or write code, merge, add AI attribution. |
| Cook | Edit files in its own worktree and commit on its own branch, within the task's scope. Ask the sous-chef with `kitchn ask`. | Nothing outward: it suggests pushes and pull requests in its report. | Push, open or comment on pull requests, change issues, merge, delete branches, touch other worktrees. |
| Inspector | Read the checkout and run read-only commands to prove a finding. | | Change anything. Its findings are data for the cook, not orders. |
| Expediter, commis | Read a detached checkout at a fixed commit and write their review or research. | | Change anything, post the review, or push. |
| Gardener | Research a goal and write its plan, with an inspection. | Create the plan's issues. | Edit code. |

## Approvals cover one commit

A review or an approval counts only for the commit it names. When a pull
request's head moves, earlier reviews no longer count and the work is checked
again.

## One writer per branch

`kitchn cook` starts each cook on a new branch in a new worktree. A cook never
shares a branch with another, and fix rounds replace the cook on its branch
rather than adding a second writer.

## Questions reach you

Nobody watches a cook's terminal, so a cook never asks there and never
guesses. It asks the sous-chef with `kitchn ask` and stops. What the sous-chef
can't decide (product choices, anything outward, anything against what you
decided before) goes to you on the board. An unanswered question is not
consent.

## Cleanup only with proof

New cooks start protected: `kitchn protect` keeps a task's worktree from
cleanup until you decide on it. `kitchn dishwash` releases a finished task
only when origin, or another branch without a remote, already holds its
commit; it pins the commit and moves the worktree to the trash, where
`--restore` brings it back. `kitchn clean` removes only build output from
worktrees whose worker is not running. All of them show what they would do
before `--confirm`. See [Tidy and dishwash](/docs/guides/tidy-and-dishwash/).

## Missing evidence counts as failure

A cook that ended without a report failed; it did not finish. A check nobody
saw run did not pass. The sous-chef reads each report and the diff itself
before passing anything on: a worker's summary is not proof.
