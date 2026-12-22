---
title: Memory and context
description: Short facts the brigade learns about a project, and the project overview every brief carries.
---

Every agent kitchn starts gets a brief. Two things in it come from the
project itself, not from kitchn: its **context**, an overview of the project,
and its **memory**, short facts learned while working on it. Both live in
`~/.kitchn-rex/projects/<project>/memory/`, never in the repository, and
both show on the board's Memory view.

## Project memory

Memory is a list of one-line facts: a command that must pass before a push, a
trap in the test suite, a convention the code follows. Each entry keeps its
date and who added it.

```sh
kitchn remember "Run just check before pushing; it includes the MSRV build"
kitchn remember --role cook "Tests that commit turn signing off"
```

Facts go into a file per role: `all.md` for every agent, or `cook.md`,
`inspector.md`, `expediter.md`, `commis.md`, `gardener.md` or `sous.md` for
one. A brief carries `all.md` and its own role's file.

Who writes decides what happens:

- **You** (from your own terminal) and **the sous-chef** write a fact
  directly.
- **Any other agent** proposes it. The sous-chef is told and accepts it, with
  `--edit` for better wording, or rejects it with a reason.

```sh
kitchn memory list                 # every file and the pending proposals
kitchn memory accept <id>          # keep a proposal
kitchn memory reject <id> --why "only true for the old build"
kitchn memory forget <id>          # drop a fact that no longer holds
```

`forget` also takes some of the fact's text instead of its id, and shows what
it removed. Only you and the sous-chef can use it.

On the board's Memory view, Enter accepts a proposal, `d` deletes an entry
or rejects a proposal, and `e` opens a file in your editor.

Each file is capped by `memoryMaxBytes` (4096 bytes by default): past it,
accepting another entry is refused and briefs include only that much. Keep
facts short and durable; a fact holds at most 400 characters.

A sous-chef whose project has no memory yet, but has a journal from earlier
work, is asked once to import 5 to 15 durable facts from it.

## Project context

The context is a short overview of the project, 2 to 3 KB: what it is, its
parts and where they live, the exact commands to build, test and run it, and
the conventions a newcomer would break. It adds only what the repository's
own instruction files (`AGENTS.md`, `CLAUDE.md`, the README) leave out. Every
brief carries it ahead of the memory, once it is accepted, and
`memoryMaxBytes` caps it too.

```sh
kitchn context                     # a commis drafts one
kitchn context show                # the accepted one, and the draft as a diff
kitchn context accept <task>@<hash>
kitchn context reject <task>@<hash> --why "misses the workspace layout"
```

`kitchn context` starts a read-only commis on origin's default branch, at the
commit origin names, in a detached checkout: never a cook's branch or a pull
request. Its final message becomes a draft. Nothing reaches a brief until
you or the sous-chef accept the draft, on the command line or on the board.
Only you or the sous-chef can start, accept or reject a context.

### When it goes stale

The heartbeat compares the accepted context with your local
`origin/<default branch>`. The context is stale once it is
`contextRefreshCommits` commits behind (50 by default), or
`contextRefreshDays` days old (14) with any new commit. Then the heartbeat
tells the sous-chef, once, which can run `kitchn context` again. The
heartbeat itself fetches nothing and starts nothing.

Set `"contextRefresh": false` to stop these notices. See
[Settings](/docs/reference/settings/).
