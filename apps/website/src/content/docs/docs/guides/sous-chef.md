---
title: Working with the sous-chef
description: Start cooks, follow them, get inspections and fixes, and send finished work out.
---

`kitchn new` opens the project's sous-chef: an agent (Claude Code unless your
`sousChef` station says Codex) in its own Rex tab, with the board above it. You talk to it in plain words; it runs
`kitchn` for you and asks before it starts anything or sends anything out.

## Talk to it

Type in its tab: "cook #42", "fix the flaky login test", "what should we do
next?". On a GitHub repository it can rank open issues with `kitchn next`:
ready ones first, then those that can stack on an unmerged branch, and why
the rest wait.

From a shell, `kitchn souschef tell 'text'` sends it a message, reopening it
first if it was closed, and says whether it was delivered or queued, with
the message's id. `kitchn souschef messages` shows whether each message was
read and its reply; a sous-chef answers one with `kitchn souschef reply <id>`. `kitchn souschef off` closes it and keeps it
closed; `on` turns it back on; `list` shows every project's sous-chef.

The sous-chef keeps a journal of your decisions, open questions and what
each worker waits on, so it remembers after a restart. A Claude sous-chef
resumes its own session; a Codex one reopens its Codex session once kitchn
has found it, and otherwise starts again from its brief and journal. Durable
facts go into the project's [memory](/docs/guides/memory-and-context/), which
every brief carries.

## Its context

A sous-chef runs all day, and a full context makes each turn slower and
costlier. Left alone, its agent compacts the conversation only once the
window is full, often in the middle of something. kitchn does it earlier, at a
quiet moment: once the context passes `compactAtPercent` in your
[settings](/docs/reference/settings/) (60 by default), it types `/compact`
into the sous-chef's tab when

- no turn is running and the last one ended at least two minutes ago,
- no message or answer waits to be typed into it,
- no dialog is open and its prompt is empty, so nothing you are typing is
  lost.

What has to survive comes from kitchn's own records: the end of the journal,
questions that wait for an answer, open tasks with their pull requests, the
open to-dos and the latest decisions. The most urgent of them go to Claude
with `/compact`. After the compaction kitchn adds the record to the
conversation, and keeps the whole of it in
`~/.kitchn-rex/sous/<project>/compact-handoff.md`. The board's System view (`u`) says, in
its watcher events, when kitchn asked for the compaction and when it happened,
or why it could not.

It works the same for a Codex sous-chef, except that Codex's `/compact` takes
no instructions, and Codex adds the record, and the board says it happened,
when its next turn starts.

`kitchn souschef compact` says how full each sous-chef's context is, or what
kitchn waits for. To start over with an empty conversation instead, use
`kitchn souschef refresh`, which asks you first.

## Start a cook

A cook is one agent on one task. `kitchn cook` (the sous-chef runs it once you
say yes) makes:

- a new worktree on a new branch, named with your branch prefix,
- a brief: the station's role card, kitchn's standards, its authority, the
  project's context and memory, and the issue or your written task,
- an agent in a new Rex tab, started with that brief.

The agent is the cook station's from your [settings](/docs/reference/settings/)
(Claude Code unless you set Codex); `--agent` and `--model` override it for one
cook. `--base` starts the branch from somewhere other than the default branch.

The cook edits and commits only in its own worktree. It never pushes, opens
pull requests, changes issues or merges. At each milestone it runs
`kitchn ping`, which you and the sous-chef read in its activity feed instead of
its terminal.

## Follow it

- The board lists each task and its stage. Enter opens its details; `o` jumps
  to its tab. See [The board](/docs/guides/board/).
- `kitchn peek <task>` shows a task's latest activity and screen without
  opening its tab.
- `kitchn status` lists open tasks; `kitchn wait` waits until they stop
  working.
- `kitchn procs` shows what each task launched, with run time, CPU and memory.
  A process past `processAlertMinutes` is reported to the sous-chef once;
  nothing is stopped automatically. `kitchn stop <task> <pid>` stops one.

The heartbeat asks a quiet cook for a status, and tells the sous-chef when it
stays quiet.

## Questions

A cook never asks in its own terminal, because nobody watches it. It runs
`kitchn ask` with the question and short options, then stops. The question goes
to the sous-chef. If the sous-chef's authority and journal cover it, it answers
with `kitchn answer`. Otherwise the question lands on the board's Questions
view for you, and your answer is typed into the cook's tab. See
[Questions](/docs/guides/questions/).

Orders go the other way with `kitchn tell <task> 'text'`: typed into the
worker's tab, signed, and recorded in its feed.

## Inspection

When a cook believes it is done, it writes a draft report and runs
`kitchn inspect` on itself. The other agent (Codex for a Claude cook, Claude for
a Codex cook) reviews its commits read only, in a pane under the cook's tab,
and tries to break the work. Its verdict is `sound`, `revise` or `blocked`, with
findings it can show.

`kitchn hold <task>` keeps a cook's finished inspections for the sous-chef
instead of typing them into the cook's tab; `kitchn hold --off <task>`
delivers what waited.

The cook checks each finding against the code, fixes the real ones and
declines the others with a reason. It inspects at most twice, then writes its
final report:

```text
Outcome: draft | done | partial | blocked
Head: <the commit after its last change>
Acceptance: <each criterion: met / not met, with evidence>
Checks: <commands run and their results>
Landing checks: <what `kitchn land <task> --commits` printed at that commit>
Inspection: <per round: the verdict, then each finding fixed or declined>
Limitations: <what is unverified or left out>
```

The sous-chef reads that report and the diff, and starts an inspection itself
if the cook skipped one.

## Fix rounds

`kitchn fix <task>` starts a fresh agent on the cook's branch with the original
brief, the previous report and the findings: the latest inspection by
default, what was said on the pull request with `--pr-threads`, or your words
with `--note`. The old tab closes. It is refused while the cook is still
working, and after two rounds unless you pass `--again`.

When someone, or a review bot, reviews a cook's pull request on GitHub, the
sous-chef hears of it and offers one round for it. Each point is fixed,
rejected with a reason or asked about, and the replies go out only on your own
yes: see [reviews of your own pull requests](/docs/reference/review-desk/#reviews-of-your-own-pull-requests).

`kitchn reopen <task>` brings a closed cook's conversation back in a new tab
instead.

## Send it out

When the work is ready, the sous-chef asks you on the board, one action per
question. On GitHub, one yes to `kitchn pr open` covers the pull request and
the push of its branch; a later commit goes out with `kitchn push`, with a new
yes. The board shows the commits and the text that would go out, and a yes
covers exactly those.

Before asking to push, the sous-chef checks that the commits are Conventional
Commits and has the cook reword unpushed ones that are not. If you open a pull
request by hand, `kitchn attach <task> <pr>` ties it to the cook so the
heartbeat follows it.

## Review, research and plans

The sous-chef also starts read-only stations, each in a detached worktree so
nothing it reads can move:

- `kitchn expedite <number>` has an expediter (Codex by default) review a pull
  or merge request at its exact head, once per head unless you pass
  `--again`. `kitchn verdict <number>` prints the settled review at the live
  head; reviews of older heads are marked stale.
- `kitchn research "<question>"` has a commis answer a question about the
  repository in `research.md`.
- `kitchn plan "<goal>"` has Claude and Codex research a goal, then a gardener
  writes the plan and has it inspected. `kitchn plan issues <task> --create`
  creates its issues and a tracking issue, only after you approve.
- `kitchn issue draft "<title>"` opens a tab that drafts an issue with you;
  `kitchn issue new` creates one at once from your terminal, and from the
  sous-chef once you approved it. The sous-chef's works on GitHub only:
  elsewhere, run the command yourself or draft the issue.

On GitHub, `kitchn next` (and the board's Issues view) ranks open issues:
ready ones first, then those that can stack on an unmerged branch, and why the
rest wait.

### Stacked cooks

Two pull requests that change the same file can conflict: whichever merges
second may have to be fixed and checked again. So on GitHub kitchn compares each
cook's files with those of your other cooks' open pull requests. It looks three
times:

- when the cook starts, at the file paths its issue or task names. A cook that
  shares one starts on top of that pull request's branch;
- when the cook runs `kitchn rebase` before it reports, at what it changed. The
  cook reads "your branch overlaps #N; consider stacking";
- when the cook is done, the sous-chef reads the same beside the ready notice.

The last two are advice: nothing moves, and no pull request on the default
branch waits for it. `kitchn rebase <task> --stack` takes the advice. It moves
only a branch that was never pushed.

Some overlaps don't count, at the start either:

- lockfiles (`Cargo.lock`, `pnpm-lock.yaml`, `package-lock.json`, `yarn.lock`,
  `Gemfile.lock`, `go.sum`) and the notes in `changes/`;
- pull requests nobody updated for 14 days;
- pull requests that no kitchn cook of this project made, one you adopted from
  someone else included.

The cook's brief and its detail on the board say "stacked on #N". When its work
is ready, the sous-chef is told how to open its pull request on top of the
other, linked with [`gh stack`](https://docs.github.com/en/pull-requests/how-tos/stacked-pull-requests).
A stack is a line, so a cook that shares a file with a pull request in the
middle of one goes on its top, and waits for all of it.

When the lower pull request merges, the cook's own commits have to move onto
what it merged into. If the cook's branch was never pushed, `kitchn rebase` does
it. If it was, the sous-chef is told once to restack it with `gh stack`. That
ends in a force push, so it asks you first. When the lower one is closed without
merging, the sous-chef asks you what becomes of the work on top.

`kitchn cook --base origin/main` keeps a cook off a stack. Pull requests from
forks and those into another branch are left out, and so is any beyond the fifty
updated last. On GitLab and Azure DevOps kitchn does not stack by files: it says
so and starts from the default branch.

## Finish and tidy up

`kitchn done <task> 'why'` marks a cook finished by hand when its work is
settled but it sits idle. `kitchn tidy` closes finished tabs and
`kitchn dishwash` moves finished worktrees to the trash, only with proof that
nothing in them would be lost; both can be undone. See
[Tidy and dishwash](/docs/guides/tidy-and-dishwash/).
