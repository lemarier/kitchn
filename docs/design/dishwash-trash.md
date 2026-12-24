# Emptying the dishwash trash

`kitchn dishwash --confirm` pins a released worktree's HEAD under
`refs/kitchn/kept/<entry>` and moves the checkout to `<home>/trash/<entry>`,
with a manifest at `<home>/trash/<entry>.json`. Nothing deletes it afterwards.
This document proposes how the trash is emptied. The owner chose option A
with `--trim` (Q39); it is built as `kitchn dishwash --empty` and `--trim`.
`--trim` reaches trash entries and released tasks' leftover worktrees, never
an open or protected task's (Q40).

**Chosen approach (Q42).** Kitchn deletes with the tools' own commands, not
its own deletion engine. `--trim` runs `cargo clean --target-dir` on cargo's own
target folder (from `cargo metadata`, refused unless it is a real folder
inside the checkout) in each folder holding a tracked `Cargo.toml` and a
`target/`, and removes `node_modules/` next to a
tracked lockfile when Git tracks nothing in it. `--empty` checks only
kitchn's records (manifest, released and unprotected task, Git's listing,
the checkout, and a pin that names its HEAD), says whether the work is
pushed, merged or only pinned, keeps it while any ignored path is not build
output or kitchn's archived report and plan (Git would delete it), then runs `git worktree remove` without
`--force` and reports Git's refusal as the reason to keep. Each preview
prints a token over the exact entries and their state, and only
`--confirm=<token>` acts. `--restore` checks an emptied entry out again, into a free path only, from
its branch or at the commit recorded when it was emptied. The open-file, file-type and quarantine checks below
were dropped: the sections that follow are the analysis that led here.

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
still keeps. The 93% describes all the folders together, not any single
folder. The preview reports what each entry would free.

## What must hold before anything is deleted for good

All of these are checked during the preview and checked again under the house
lock (`Home::lock`) just before each deletion, with nothing slow in between, as
`final_check` does today. A check that fails keeps the entry. So does a check
that cannot prove the entry is safe, for example because a probe cannot read
what it needs. Age only decides which entries are considered. It never proves that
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
3. **No uncommitted work.** `clean()` passes: `git status` shows no changes
   and no untracked files. `git ls-files -v` must show no file with the
   `assume-unchanged` or `skip-worktree` flag, because `git status` does not
   report edits to such files. Any flagged file keeps the entry. So does a
   Git lock on the worktree.
4. **Every ignored path is known build output.** A directory's name alone
   does not prove its contents can be rebuilt. This repository ignores
   `/target/`, so a `target/local.sqlite` would be ignored too. An ignored
   path counts as build output only when it is on a list kept per toolchain:
   - Cargo: `target/` next to a tracked `Cargo.toml`;
   - npm, pnpm or Yarn: `node_modules/` next to a tracked lockfile.

   It must also contain no data or secret files, such as `.sqlite`, `.db` or
   `.env`. Any other ignored path keeps the entry, and the preview lists it.
5. **Nothing uses it.** No task uses the path (`used()`), and the task is not
   protected. `lsof +D <path>` finds no process with its working directory or
   an open file under the path, wherever that process started. Tidy's probe
   (`lsof -d cwd`) checks working directories only, so it is not enough here.
   A probe that fails, or whose output cannot be read completely, keeps the
   entry.

The deletion is restartable. It records the intent, applies the deletion,
then marks it done:

1. **Intent.** The manifest gets `emptyingAt`, written through a temporary
   file as `write_entry` does today.
2. **Apply.** `git worktree remove --force <path>` deletes the checkout and
   clears Git's administrative record of it.
3. **Done.** The task record gets `trash_emptied_at`, a key that
   `reopen_restored` already clears, but only if the record still names this
   `trash_path`. If the task id was reused, the newer record is left as it
   is. Last, the manifest moves to `<home>/trash/emptied/`.

Until step 3 finishes, the manifest stays at the top level of the trash, where
`entries()` finds it. A restart reads the `emptyingAt` marker. If the checkout
is gone, the restart finishes step 3. If the checkout is still whole and passes
every check again, the restart applies step 2. Otherwise it rolls back: it
clears the marker, keeps the entry, and reports it. Pins and branches stay. A
ref costs nothing, and it is the recovery path.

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
  keeps the entry:
  - a changed HEAD, a moved pin, or a symlinked or outside path;
  - a `restoringAt` marker or an invalid manifest;
  - untracked or uncommitted files, or an edited file flagged
    `assume-unchanged` or `skip-worktree` (the test also checks that the edit
    survives);
  - an ignored path that is not on the toolchain list, or a
    `target/local.sqlite`;
  - a Git lock, a protected task, or a task that uses the path;
  - a process whose working directory is inside the path, or a process
    started elsewhere that holds a file open inside it.

  An unreadable process list, origin, or folder also keeps the entry.
- **Race:** a condition changes between the preview and the final check, and
  the entry is kept. Age uses a fixed clock, never a sleep.
- **Interruption:** the test stops after each step of the deletion sequence,
  including after the removal and before the task record is saved, then checks
  that the next run finishes the deletion or rolls it back. A variant reuses
  the task id before the retry, and the newer record must stay untouched.
- **Trim:** after `--trim`, `--restore` brings the checkout back and
  `kitchn reopen` works.
- **End-to-end:** extend `crates/kitchn/tests/e2e/cook_to_done.rs` with this
  flow: dishwash, then empty, then a `--restore` that refuses with the
  recovery commands, then those commands recover the pinned commit in each of
  three cases: the branch is unchanged, it has moved on, or the entry was
  detached.

## Recovering from a mistake

The commits survive, because pins are never deleted. The emptied manifest
keeps the repository, the old path, the branch and the pin. For an emptied
entry, `kitchn dishwash --restore <task>` reports that the checkout is gone and
prints the recovery commands, with placeholders in angle brackets:

```sh
# The entry had a branch that still exists and no other worktree has checked out:
git -C <repo> worktree add <free-path> <branch>
# Detached, deleted, or checked out elsewhere: start from the kept ref.
git -C <repo> worktree add --detach <free-path> refs/kitchn/kept/<entry>
```

If the branch has moved on since the entry was trashed, the first command
gives its newer tip. The pin still holds the trashed commit.

What cannot come back is the build output, which a build recreates, and any
ignored file. Check 4 makes sure that only known build output is ever deleted
this way. Under option B, a wrongly deleted entry is a defect that
needs a regression test before the sweep runs again.
