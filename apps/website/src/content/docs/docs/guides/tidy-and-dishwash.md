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
| `kitchn clean` | `target/` in idle worktrees. Build output only. | Building again. |

All three only show what they would do until you pass `--confirm`.

## Tidy: close finished tabs

`kitchn tidy` closes:

- inspection panes whose result is saved (the cook reads the saved file, not
  the pane);
- a cook's tab once it finished: its final report names the worktree's head,
  it has been quiet for ten minutes, and its screen does not end on an open
  question.

Live work always keeps a tab open, even for a cook marked done: an order or
reopen in the last ten minutes, a command since its last report, an
inspection not yet delivered, or a process it left running. Before closing a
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
- it is protected (new cooks start protected; see below);
- its worktree has uncommitted or untracked changes, or a Git lock;
- its commits are not proven safe elsewhere.

The proof is where the worktree's commit already lives. With an `origin`
remote, origin must list a branch that contains it right now; a remote that
doesn't answer keeps the task. Without a remote, another branch or a tag
must contain it, so the work stays until it is merged.

When a task passes, dishwash first pins its commit at
`refs/kitchn/kept/<task>-<time>`, then closes its pane, then moves the whole
worktree (branch, build output, ignored files) into the trash. Emptying the
trash is up to you.

```sh
kitchn dishwash                    # what would be kept or released, and why
kitchn dishwash --confirm          # do it
kitchn dishwash --restore <task>   # move it back and open the task again
```

`--restore` moves the latest trashed worktree back and reopens the task,
protected, so `kitchn reopen <task>` works. The pin stays either way.

## Protection

`kitchn protect <task>` keeps a task's worktree from dishwash and clean until
you decide on it. New cooks start protected; `kitchn protect --off <task>`
lifts it once you are done with the work. The sous-chef asks before lifting
protection or confirming a cleanup.

## Disk space

`kitchn disk` shows free space and each open cook's build output.
`kitchn clean` removes `target/` from worktrees whose worker is not running.
Below `minFreeGb` free (30 GB by default), the watcher warns and cleans idle
worktrees' build output for you.
