---
title: Tidy and dishwash
description: Closing finished tabs, releasing finished worktrees only with proof, and bringing them back.
---

Finished work leaves two things behind: tabs, and worktrees. kitchn cleans
them up in two separate steps, and both can be undone.

| | Removes | Can be undone with |
| --- | --- | --- |
| `kitchn tidy` | Finished panes and tabs. The worktree stays. | `kitchn reopen <task>`, for a cook |
| `kitchn dishwash` | Finished tasks' worktrees, moved to the trash. | `kitchn dishwash --restore <task>` |
| `kitchn dishwash --trim` | Build output in the trash and in released tasks' leftover worktrees. | Building again. |
| `kitchn dishwash --empty` | Trash entries, for good. The pin of each commit stays. | The commands `--restore` prints. |
| `kitchn clean` | `target/` in idle worktrees. Build output only. | Building again. |

All of them only show what they would do until you pass `--confirm`.

## Tidy: close finished tabs

`kitchn tidy` closes:

- inspection panes whose result is saved (the cook reads the saved file, not
  the pane);
- a cook's tab once it finished: its final report names the worktree's head,
  it has been quiet for ten minutes, and its screen does not end on an open
  question.

Live work always keeps a tab open, even for a cook marked done: an order or
reopen in the last ten minutes, a command since its last report, an
inspection not yet delivered, a process it left running, or a background job
(`kitchn job`) of its own or in its worktree that runs. Before closing a
cook's tab, tidy saves its last screen.

The watcher runs tidy for you. `kitchn reopen <task>` brings a closed cook's
conversation back in a new tab; `--say` gives it a first message. Only cooks
reopen. A closed inspection keeps its result in its `inspection.md`
(`kitchn status --json <task>` gives the path); to check the work again,
run a new `kitchn inspect`.

`kitchn done <task> "<why>"` marks a cook finished by hand, when its work is
settled but it sits idle, so tidy can close it.

## Dishwash: release worktrees, only with proof

`kitchn dishwash` releases finished tasks and moves their worktrees to
`~/.kitchn-rex/trash/`. It never deletes a checkout. A task stays when:

- its worker is still working, starting or waiting on someone;
- a background job of its own, or one in its worktree, runs;
- it is protected (new cooks start protected; see below);
- its worktree has uncommitted or untracked changes, or a Git lock;
- its commits are not proven safe elsewhere.

The proof is where the worktree's commit already lives. With an `origin`
remote, origin must list a branch that contains it right now; a remote that
doesn't answer keeps the task. A squash merge leaves the cook's own commits on
no branch, so a pull request that merged or closed at a head with all the
worktree's work counts too, also when it was rebased onto a newer main first;
one that ended at an older head does not. Without a remote, another branch or
a tag must contain it, so the work stays until it is merged.

When a task passes, dishwash first pins its commit at
`refs/kitchn/kept/<task>-<time>`, then closes its pane, then moves the whole
worktree (branch, build output, ignored files) into the trash. Emptying the
trash is up to you (see below).

```sh
kitchn dishwash                    # what would be kept or released, and why
kitchn dishwash --confirm          # do it
kitchn dishwash --restore <task>   # move it back and open the task again
```

`--restore` moves the latest trashed worktree back and reopens the task,
protected, so `kitchn reopen <task>` works. The pin stays either way.

## Emptying the trash

The trash keeps everything until you empty it. Two commands do. Each
previews first and prints a token; only `--confirm=<token>` deletes, and only
what that preview showed:

```sh
kitchn dishwash --trim [<entry or task>]                    # build output that would go
kitchn dishwash --trim --confirm=<token> [<entry or task>]  # delete it; checkouts stay
kitchn dishwash --empty [<entry>]                           # each entry: age, size, proof, verdict
kitchn dishwash --empty --confirm=<token> [<entry>]         # delete the entries that pass
```

The token is a digest of what the preview would do: each entry, its paths and
their real paths, its checkout (HEAD, branch, `git status`, Git's record and
lock), its sizes, cargo's target folders and the environment cargo reads. If
any of that changed, the confirmation deletes nothing and asks for a new
preview. Each entry is also judged again right before its own command.

`--trim` runs the tools' own cleanup and nothing else: `cargo clean
--target-dir <dir>` in each folder with a tracked `Cargo.toml` and a
`target/`, where `<dir>` is the target folder `cargo metadata` names there,
and it removes each `node_modules/` next to a tracked lockfile that holds no
tracked file. Every path must resolve to a real folder inside the checkout,
with no symlink on the way, or the worktree is kept; so is one whose target
folder cargo puts elsewhere (`CARGO_TARGET_DIR`, a shared `target-dir`). When
one command succeeds and a later one is refused, the run is reported as
partial and exits non-zero. It
works on the trash and on worktrees that only released, unprotected tasks
still name, never on an open or protected task's. The checkout stays, so
`--restore` still works.

`--empty` takes an entry only when its records hold: its manifest, its
released and unprotected task record, and `git worktree list` still name it,
it holds the checkout that was moved, no task uses it, and its pin names its
commit. Work that is only in its pin (`pin only`) is eligible too. The
preview says where the commits are besides the pin, from branches and
remote-tracking branches only: `pushed`, `merged`, or `pin only`. The confirmation runs `git worktree remove` without
`--force`, so Git refuses a tree with changes, untracked files or a lock; its
refusal keeps the entry and is shown as the reason. Git would delete ignored
files with the tree, so an entry is kept while any ignored path is not build
output (`target/` next to a tracked `Cargo.toml`, `node_modules/` next to a
tracked lockfile) or kitchn's report and plan as archived: the preview lists
the first few, such as a `.env` or a local database.

Pins and branches always stay. `kitchn dishwash --restore <task>` on an
emptied entry checks the work out again at its old path, only when nothing is
there: from its branch if it still exists (where the branch is now),
otherwise detached at the commit recorded when it was emptied.
`kitchn protect <task>` works on a trashed entry and keeps it from both
commands. An unreadable task record anywhere in the house keeps every entry.
`kitchn status` shows what the trash holds and what the last preview found
it can free.

## Protection

`kitchn protect <task>` keeps a task's worktree from dishwash and clean until
you decide on it. New cooks start protected; `kitchn protect --off <task>`
lifts it once you are done with the work. The sous-chef asks before lifting
protection or confirming a cleanup.

## Disk space

Each project keeps its disk in check by itself. Every five minutes the
watcher trims the build output of each kitchn worktree that is idle:

- no task using it is working, blocked or starting, and no agent of its
  tasks is alive, even idle: it may build again any moment;
- no job runs for it, no other work runs in its tasks' panes or in the
  worktree (shells aside), and no process has a file in it open;
- it is not the project's warm build (`projects.<name>.warmTarget`);
- no file outside build output changed, and no commit was made, for
  `trimIdleHours` (2 by default).

Protected worktrees are trimmed too: protection keeps code and branches, not
build output. Trimming is what `kitchn dishwash --trim` does, with the tools'
own commands: `cargo clean` with the target folder cargo names, and each
`node_modules/` next to a tracked lockfile. Source and other untracked files
stay. Right before the trim, under the house lock, kitchn judges the worktree
and its build output again; if anything changed (a folder became tracked, a
file appeared), it keeps the output and records why. Below `minFreeGb` free (50 GB by default) or a tenth of the disk, 15
idle minutes are enough and the largest go first. Below `diskFloorGb` (10 GB)
every sous-chef and the System view hear of it, with the biggest worktrees.

Each trim goes in the task's feed and the System view: "app: trimmed 71 GB
from #89 (idle 3 h)". `kitchn disk` shows what the next pass trims, and when.

Once an hour the watcher also looks at each project's finished cooks that
stay protected. Those whose pull request merged or closed, or whose branch is
pushed and finished `releaseAfterDays` (3) ago, come to you as one board question per
project: release all, keep, or "pick #89 #91". Each cook is asked about once.
Released ones are unprotected and handed to `kitchn dishwash --confirm`,
which still keeps any whose commits are not safe elsewhere. When it keeps one
you released, the board asks what now, with the reason, and the sous-chef
hears it too, once per reason.

`kitchn clean` removes `target/` from worktrees whose worker is not running,
on request.
