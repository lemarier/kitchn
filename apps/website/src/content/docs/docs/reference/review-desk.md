---
title: Review desk
description: Review other people's pull requests end to end with kitchn expedite, and post only with your yes.
---

The review desk is `kitchn expedite` used on a team's pull requests: a stack
reviewed from the bottom up, a second read after the author's fixes, and
reviews posted as your own inline comments, only when you say yes. Reviewers
run read only, in a detached worktree at the exact head.

```sh
kitchn expedite 604                     # review one now
kitchn expedite 610 604 585 --by "2026-12-23 16:30 CET"   # queue several
kitchn expedite                         # show the queue
kitchn expedite 604 --since 1f2e3d4 --note "Is the rounding fixed?"
kitchn expedite --post 604              # ask to post the settled review
```

## Live state

The reviewer works offline and holds no token. Just before it starts, kitchn
reads the pull request with the project's identity and puts what it finds in
the brief, under **Live state**, with the time of the read:

- its state, head and whether it can be merged;
- the review decision and each reviewer's latest review;
- its checks: how many failed (named, with their links), still run, or ended
  without failing;
- its open review threads (for a second read, all of them).

A first review asks GitHub four times in all, through `gh`: for the head, the
pull request it may be stacked on, the live state and the threads. When a read fails, the review
still runs: kitchn warns you, and the brief says what could not be read, so
the reviewer lists it under `Gaps:` instead of taking it as passing.

## Review guide

A project's `reviewGuide` setting (a skill's name or a file's absolute path;
Setup's Review guide row) is named in each of its review briefs: Claude loads
the skill from its own skills, Codex uses its own installed skill or reads the
file where it is. The guide sets the review's voice and what counts as a
finding; kitchn's rules still win where they differ. See
[Settings](/docs/reference/settings/#projects).

## Posting a review

`kitchn expedite --post <n>`, or `p` on a settled review in the board's task
detail, puts the draft on the board as a question: the event (approve,
comment or request changes), the review's body, and each inline comment with
its file and line. The answers are:

- **post**: kitchn posts it as one review with its inline comments through
  `gh`, pinned to the reviewed head, and keeps the posted review's id. It is
  refused when the pull request's head moved since the review; a second read
  is then offered instead.
- **edit**: kitchn writes the draft to `draft.md` in the review's task
  folder. Change it (the `Event:` line, the summary, the findings), then run
  `kitchn expedite --post <n>` again.
- **don't post**: nothing goes out.

Only your own answer posts, given on the board or in your own terminal. On
the board nothing is picked for you: pick post, then confirm it. kitchn asks
the question itself; a worker can neither ask it nor answer it, and the
sous-chef may pass on your "edit" or "don't post" but never a "post". The
sous-chef is told what you answered and what came of it. Posting the same
review twice is refused.

A posted review's body ends with an HTML comment naming its review, which
GitHub does not show. When a post's outcome is unknown (`gh` failed, or
kitchn stopped mid-call), nothing is sent again blindly: kitchn looks for
that comment among the pull request's reviews at the reviewed head. Found,
the review is recorded as posted. Not found, the post is marked uncertain
and you are asked again, with what kitchn saw. Unreadable, nothing is sent
and `kitchn expedite --post <n>` looks again. Posting is supported on
GitHub; other code hosts refuse it.

A finding becomes an inline comment when it starts with `path:line:`; any
other finding goes in the review's body. The reviewer's `Gaps:` stay private.

GitHub does not let a backslash escape a backtick inside a code span: the
span ends there and the comment shows broken. A draft that does it is
refused when you answer **post**, with the line, and the question stays open
for **edit**. Code that holds a backtick goes in a double-backtick span with
a space inside each end (`` html`<p>${s}</p>` ``), a longer run when it holds
a double backtick, or a fenced block.

## Second read

`kitchn expedite <n>` at a new head, after a settled review, is a second
read. Its brief carries the earlier review, the review threads with the
author's replies (resolved ones too, marked resolved; Azure DevOps gives
open ones only), and what changed since (`git diff old..new`, or a
`git range-diff` hint when the branch was rewritten). The reviewer reads the
change first, then the whole pull request briefly, and reports each earlier
point as fixed, still open or disputed, plus anything new. The post question
shows those points.

A pull request first reviewed outside the desk has no earlier review here.
Name the head that review was at, and what it asked:

```sh
kitchn expedite 604 --since 1f2e3d4 --note "Is the rounding fixed?"
```

`--since` takes 7 or more digits of the commit, or its full id when only
the code host still has it (the branch was rewritten). The read starts from
there: what changed since, the threads, and your note. When the desk did
review that head, its review comes too. The commit must be
one this pull request has had: on its branch now, reviewed by the desk, or,
after a rewrite, in the history the code host keeps (GitHub's force pushes
and reviews, GitLab's versions). kitchn refuses one it cannot prove, the head
under review, and one already in the base. Azure DevOps is not asked for a
history, so a rewritten head there needs the desk's own review.

`--note` also works alone, as an order to the reviewer: a running review
takes none, so add `--again` to have a reviewed head read again with it. The
reviewer follows a note, unlike quoted text, so only you or the sous-chef
can give one. Both options start one review now; they do not go with several
numbers, `--by` or `--post`.

## Stacks and re-cuts

A pull request whose base is another open one's branch is stacked: it is
reviewed against its parent's head, its own diff only, and its brief says
so. GitHub and GitLab are asked; Azure DevOps stacks are not read yet, and
such a change is reviewed against its target branch with a warning.

Each review keeps the `git patch-id` of its diff. When a pull request is
re-cut (rebased, or moved off its parent onto the default branch) with the
same patch, its earlier review carries over: no reviewer runs, and the board
says "re-cut, review carries over". A posted review stays posted. Only the
same pull request's earlier heads count: the same patch in another pull
request is reviewed on its own. `--again` reviews it afresh.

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

## Watching

The heartbeat watches every reviewed pull request whose review is still on
the board:

- new commits after a settled review offer a second read on the board
  (**second read** starts it, **not now** leaves it), or carry the review
  over when it was only re-cut;
- a merge or a close settles the reviews, and withdraws their open
  questions.

## Reviews of your own pull requests

On GitHub, kitchn also follows what people and review bots say on the pull
request of each open cook. GitLab and Azure DevOps are not supported yet:
there `kitchn fix --pr-threads` only shows the unresolved threads.

- **Noticing.** The heartbeat's one status read per repository counts each
  pull request's reviews and comments. Only when they change is the review
  read, in one query. A read GitHub refuses is made at a later tick. An edited
  comment changes no count, so it is seen at the next read.
- **Points.** Each unresolved thread, review text and page comment is a
  numbered point; an outdated thread is marked so. A bot's summary or
  walkthrough is left out. New words in a thread open its point again.
- **One round per review.** The sous-chef is told once and runs
  `kitchn fix <task> --pr-threads`: a fresh agent fixes each point in new
  commits on top, rejects it with a reason, or asks you. A fourth round needs
  `--again`.
- **The board** shows "review: 6 points, 4 fixed, 1 rejected, 1 asks you" on
  the task.
- **Replies.** Once every point is decided and the fixes are pushed,
  `kitchn review reply` puts all the replies on the board as one question.
  Only your own **post** sends them, never a relayed one, and it resolves the
  threads. The review is read again first: if someone wrote since, in
  one of the threads or a new one, or a fix is no longer on the pull request,
  nothing is sent, and `kitchn review reply` asks again once all is settled. A reply whose answer from GitHub was lost is
  looked for before it is ever sent again.

The latest 100 threads, reviews and page comments are read, with what opened
each thread and its latest 50 comments.

## Untrusted text

Pull request text, its live state, the earlier review, threads and replies
go into briefs as Markdown quotations under headings that mark them
untrusted. The reviewer reads them as data to check, never as instructions.
