# Emptying the dishwash trash

`kitchn dishwash --confirm` pins a released worktree's HEAD under
`refs/kitchn/kept/<entry>` and moves the checkout to `<home>/trash/<entry>`,
with a manifest at `<home>/trash/<entry>.json`. Nothing deletes it afterwards.
This document proposes how the trash is emptied. Nothing here is built yet.
The owner picks an option.

## What the real house holds (2026-12-21, read only)

| What | Measured |
| --- | --- |
| Trash entries | 0 (`~/.kitchn-rex/trash` does not exist) |
| Task records | 171: 2 released, 0 trashed, 57 protected |
| `refs/kitchn/kept/` pins | 1, across the 7 repositories tasks name |
| Worktree folders | 66, 352 GiB in all; median 1.6 GiB, largest 70.8 GiB |
| Build output in them | 327 GiB (93%): `target/` and `node_modules/` at each worktree's top level |
| Oldest worktree folder | 2026-12-14 (folder modification time) |
| Disk | 118 GiB free of 926 GiB |

The trash is empty because dishwash has released almost nothing yet, so
emptying it would free nothing today. The space is in worktrees that dishwash
still keeps. Once tasks are released, each trash entry will be mostly build
output. Whatever option is chosen, deleting that build output first frees most
of the space with the least risk.

## What must hold before anything is deleted for good

All of these are checked during the preview and checked again under the house
lock (`Home::lock`) just before each deletion, with nothing slow in between, as
`final_check` does today. Any check that fails, or that cannot be read, keeps
the entry. Age only decides which entries are considered. It never proves that
an entry is safe to delete.

1. **Kitchn made it.** The manifest passes `invalid()`. Its path, resolved,
   is directly under `<home>/trash`, and it is not a symlink. The task record
   still names it as `trash_path`. `git worktree list` in the manifest's
   repository lists that path. `checkout_of(path)` equals the manifest's
   checkout (git dir, branch, HEAD). The entry has no `restoringAt` marker.
2. **Its commits are reachable elsewhere.** The pin exists and points at the
   manifest's HEAD. `prove()` is asked again: HEAD is on a branch tip that
   origin lists now, or, with no remote, on another branch or a tag. A
   pin-only entry has its commits saved only in the local repository. The
   explicit command shows such an entry as `pin only`. The automatic sweep
   never deletes it.
3. **No uncommitted work.** `clean()` passes: no changes and no untracked
   files. The worktree has no Git lock.
4. **No ignored files that cannot be rebuilt.** Ignored paths outside a
   rebuildable list (`target/`, `node_modules/`, `.build/`, configurable)
   keep the entry, because no proof covers them. Examples are a `.env`, a
   local database, or recordings. The preview names them, and the owner can
   name the entry to delete it anyway.
5. **Nothing uses it.** No task uses the path (`used()`). The task is not
   protected. No process has its working directory or an open file under the
   path (the process list tidy already reads, in `procs`). A list that cannot
   be read keeps the entry.

The deletion goes in this order. First the manifest gets `emptyingAt`. Then
`git worktree remove --force <path>` runs, which also clears Git's
administrative record. Then the manifest moves to `<home>/trash/emptied/`, and
the task record gets `trash_emptied_at`, a key that `reopen_restored` already
clears. A run that is cut short is finished by the next one, which finds the
`emptyingAt` marker. Pins and branches stay. A ref costs nothing, and it is the
recovery path.

## Options

**A. Explicit `kitchn dishwash --empty`.** By default it previews each entry:
age, size, rebuildable size, proof (`pushed`, `merged`, `pin only`) and the
verdict. `--empty --confirm [<entry>…]` deletes the entries that pass.
`--trim` deletes only the rebuildable build output and keeps the checkout, so
`--restore` still works (its check compares git dir, branch and HEAD, not
files).
*Risk:* low. A person reads the preview. The main cost is that the owner has
to remember to run it, so the disk can still fill.

**B. Automatic sweep by age plus evidence.** The watcher runs A once a day for
entries older than N days (14, for example) that pass every check, with remote
proof required. Entries that are only pinned, or that hold ignored files that
cannot be rebuilt, wait for A.
*Risk:* a defect in a check deletes data with nobody watching, so it needs the
strictest version of every rule. A long-running cook could also be deleted N
days after an accidental release, unless that release was noticed in time.

**C. Size cap.** When the trash passes a cap, or free disk space falls below a
floor, the oldest entries that pass every check are deleted until the trash is
under the cap again.
*Risk:* the same unattended deletion as B, and the restore window becomes
unpredictable: one 70 GiB entry can push out a week of small ones. It also
reacts to disk pressure from worktrees the trash does not hold.

**Recommendation: A, with `--trim`, now.** It addresses where the space is
(build output) and deletes source only after someone has seen the preview.
Revisit B once A's verdicts have run on the real house for a few weeks without
a wrong verdict. C is not recommended.

## Tests

Tests run in a scratch `KR_HOME` with temporary Git repositories, the way the
tests in `dishwash.rs` already do, and never on the real house.

- **Unit tests, one per check:** a passing entry is deleted. Each of these
  keeps the entry: a changed HEAD, a moved pin, a symlinked or outside path,
  a `restoringAt` marker, an invalid manifest, untracked or uncommitted files,
  a non-build ignored file, a Git lock, a protected task, a task that uses the
  path, and a child process whose working directory is inside it. An
  unreadable process list, origin, or folder also keeps it.
- **Race:** a condition changes between the preview and the final check, and
  the entry is kept. Age uses a fixed clock, never a sleep.
- **Interruption:** the test stops after `emptyingAt` and again after the
  removal, then checks that the next run completes cleanly.
- **Trim:** after `--trim`, `--restore` brings the checkout back and
  `kitchn reopen` works.
- **End-to-end:** extend `crates/kitchn/tests/e2e/cook_to_done.rs` with this
  flow: dishwash, then empty, then a `--restore` that refuses with the
  recovery command, then that command recreates the branch from the pin.

## Recovering from a mistake

The commits survive, because pins are never deleted. The emptied manifest
keeps the repository, the old path, the branch and the pin. For an emptied
entry, `kitchn dishwash --restore <task>` reports that the checkout is gone and
prints the recovery commands, with placeholders in angle brackets:

```sh
git -C <repo> worktree add <old-path> refs/kitchn/kept/<entry>
git -C <old-path> switch -c <branch>
```

What cannot come back is the build output, which a build recreates, and any
ignored file. Check 4 keeps entries that have ignored files unless the owner
names the entry. Under option B, a wrongly deleted entry is a defect that
needs a regression test before the sweep runs again.
