# CLI output

The ten commands the owner runs most, what each prints today, and a
clearer human output for each. Nothing here is built yet: this is the
proposal to approve.

The "today" blocks are each command's own format strings (named under each
heading) filled with the board's demo house (`acme`, `demo`, the cooks of
[the audit](board-audit.md)). They were not captured from live runs,
which need Rex, a code host and a real house.

## Rules for every command

1. **One summary line first**, in words: what happened or what stands. The
   detail follows, indented or in columns.
2. **Columns aligned**, numbers right-aligned, ages relative (`4m`, `2h`,
   `3d`) as the board shows them; absolute times only in `--json`.
3. **Colour only on a terminal**, and never as the only signal: a glyph or
   word carries the meaning (`✗ failed`), colour repeats it. `NO_COLOR` and a
   pipe turn it off. The colours are the board's: magenta for what waits on
   the owner, red for failures, blue for work, green for done, dim for the
   rest.
4. **The next step last**, as a command the owner can paste: `next: kitchn
   …`. Only when there is one.
5. **Scripts keep their contract.** `--json` is unchanged. Where a script
   reads plain output today (`kitchn cook` prints `id<TAB>pane<TAB>worktree`),
   that stays the output when stdout is not a terminal.
6. **Errors say what to do**, on stderr, without the `kitchn:` prefix doubled
   by `Error:`.
7. **Written tasks by their title**, never `cook #?`.

## `kitchn new`

Today (`new.rs`, `run_new`):

```text
acme · GitHub acme-co/acme · gh
  first time: kitchn setup sets your name, the agents and checks the tools; defaults meanwhile
sous-chef and board are open in Rex: tell the sous-chef what to cook, or press n on the board
```

Proposed:

```text
✓ acme is ready: its sous-chef and board are open in Rex

  repository   acme-co/acme on GitHub
  settings     kitchn's defaults (kitchn setup to choose agents and your name)
  trust        claude and codex trust this checkout

next: tell the sous-chef what to cook, or press n on the board
```

The summary says the outcome; the facts become labelled rows; the first-time
note becomes the `settings` row instead of a sentence among others.

## `kitchn status`

Today (`status.rs`): a fixed-width table with the full output path on every
row, and `no open tasks` on stderr when empty.

```text
TASK                                         ROLE      AGENT   STATE          OUTPUT
acme-i33                                     cook      codex   done           /Users/dana/.kitchn-rex/tasks/acme-i33/report.md
acme-i35                                     cook      claude  done           /Users/dana/.kitchn-rex/tasks/acme-i35/report.md
acme-i37                                     cook      claude  working        /Users/dana/.kitchn-rex/tasks/acme-i37/report.md
acme-i39                                     cook      codex   failed         /Users/dana/.kitchn-rex/tasks/acme-i39/report.md
…
```

Proposed: grouped as the board groups them, the title instead of the path,
the output path only with `--paths`. As on the redesigned board, a
sous-chef's question about a task stands in for it: Q3 is #35's push, so
#35 is not listed again. Rows outside the current project name it.

```text
3 need you · 7 working · 2 settled

NEEDS YOU
  ? Q1    demo's sous-chef: start cooks on the 2 ready onboarding issues?   demo        48m
  ? Q3    acme's sous-chef: push #35 (never pushed, 3 commits) and open its PR?    24m
  ✗ #39   dark mode for the settings page        codex    failed: restart or close it    2h
WORKING
  ? #44   export invoices as csv                 claude   asked its sous-chef            12m
  ● rename the export settings page              claude   done: inspection next          38m
  ● #37   fix the flaky login redirect test      claude   fixing (round 2)                2m
  ● #41   add rate limiter to the api gateway    claude   cooking                         1m
  ● #42   move billing webhooks onto the queue   codex    inspecting                      6m
  ◌ #7    onboarding checklist copy              claude   starting                  demo
  ● PR #118 review                               codex    working                         3m
SETTLED
  ◎ #33   upgrade tokio to 1.48                  codex    PR #120 in review               4h
  ✓ split the onboarding epic into issues        claude   plan written              demo  1h

next: kitchn board    (answer Q1 and Q3, then restart or close #39)
```

`no open tasks` becomes `Nothing open. next: kitchn cook "<task>"` on stdout.

## `kitchn cook`

Today (`cook.rs`): one tab-separated line for scripts, warnings on stderr.

```text
acme-i45	block:0193…	/Users/dana/.kitchn-rex/worktrees/acme/i45
```

Proposed, on a terminal (the tab-separated line stays for pipes):

```text
✓ cooking #45 retry failed webhook deliveries, with claude

  branch     dana/retry-failed-webhook-deliveries from main
  worktree   ~/.kitchn-rex/worktrees/acme/i45
  tab        open in Rex (kitchn peek acme-i45 to look in)

next: it pings at each milestone; kitchn board acme follows it
```

Warnings keep their own lines, before the summary, as `!` lines:
`! only 18G free; each Rust cook can build several GB (kitchn clean)`.

## `kitchn ask` and `kitchn answer`

Today (`ask.rs`):

```text
Asked Dana on the board's Questions tab (Q3). Stop here: the answer will be typed into this terminal.
answered acme-i44 Q1
answered the sous-chef Q3
acme-i44 had no open question; sent it anyway
```

Proposed:

```text
? asked Dana as Q3, on the board's Questions tab
  stop here: the answer arrives in this terminal

✓ answered cook #44 export invoices as csv (Q1): CSV
  its sous-chef was told

! cook #44 had no open question: your text was sent to its tab anyway
```

`ask` is read by agents: it keeps "stop here" as its own line, the part an
agent must act on. `answer` names the task by reference and title and echoes
the answer, so the owner sees what was sent.

## `kitchn next`

Today (`next.rs`): `state`, number and a 60-column title, unaligned reasons.

```text
ready     #45    Retry failed webhook deliveries from the dashboard           ready · part of #40
ready     #48    Show the API key's rate limit in the response headers        ready
blocked   #46    Alert when the webhook queue backs up                        blocked by #45
pr        #43    Remove the legacy session store                              PR #121 open
tracking  #40    Billing reliability                                          tracking issue: 0/3 done
```

Proposed:

```text
3 ready to cook · 4 waiting

READY
  #45  Retry failed webhook deliveries from the dashboard        part of #40
  #48  Show the API key's rate limit in the response headers
  #50  Document the export formats for finance
WAITING
  #46  Alert when the webhook queue backs up                     blocked by #45
  #49  Audit log: filter by actor                                blocked by #35
  #43  Remove the legacy session store                           PR #121 open
  #40  Billing reliability                                       tracks 3, none done

next: kitchn cook 45
```

Titles cut with `…` to the terminal's width instead of at 60 characters.

## `kitchn peek`

Today (`peek.rs`):

```text
acme-i37 · cook · working · dana/fix-the-flaky-login-redirect-test

── activity (latest last)
2026-12-18T13:50:00Z  question  Q1: Keep the old redirect helper for the admin app?
2026-12-18T14:20:00Z  event    @b4d2e91  inspection: revise · 2 findings
2026-12-18T14:51:00Z  ping     @c0ffee1+  fixing finding 2: the redirect waits on the session cookie now

── screen of block:0193…, captured 2026-12-18T15:00:00Z (last 40 lines)
…
```

Proposed:

```text
● #37 fix the flaky login redirect test · fixing (round 2) · claude · heard 2m ago
  branch dana/fix-the-flaky-login-redirect-test · +64 −41 in 4 files

ACTIVITY                                         newest last
   1h  ?  Q1 Keep the old redirect helper for the admin app?
  40m  ◆  inspection: revise · 2 findings           b4d2e91
   9m  ●  fixing finding 2: the redirect waits on   c0ffee1 + changes
          the session cookie now

SCREEN                                           captured now
…
```

Ages instead of timestamps, the checkpoint in its own right-aligned column,
long pings wrapped under their text.

## `kitchn done`

Today (`done.rs`):

```text
acme-i39 marked done; kitchn tidy closes its tab
acme-i39 was already marked done: runner replaced, redo later
```

Proposed:

```text
✓ #39 dark mode for the settings page is done: runner replaced, redo later
  its worktree and branch stay until kitchn dishwash

next: kitchn tidy closes its tab
```

## `kitchn usage`

Today (`usage.rs`): one provider per line, every window tightest first, with
a bar of what is left, the share left and the reset; `—` for a provider or a
reset not read yet. On a terminal with colour the bars are green above 50%
left, yellow from 20% to 50%, red below 20%; in a pipe or with `NO_COLOR` the
same text comes out plain. `--json` gives the readings, each window with
`remainingPercent` beside `usedPercent`.

```text
claude ▕█▎░░░░░░░░▏ 13% left 5h · resets 16:35 · ▕███▊░░░░░░▏ 38% left wk · resets Mon 15:00
codex  ▕▍░░░░░░░░░▏ 4% left wk · resets Sat 20:00 · ▕█████▉░░░░▏ 59% left 5h · resets 18:20
```

The board's header shows the same in the most detail that fits, down to
`claude ▕▌░░░▏13% · codex ▕▏░░░▏4%`; when even that does not fit beside the
tabs it takes a row of its own. `u`, or a tap on it, opens the System
view: each window's bar, what is left and used, its reset and the time
until it; disk free (in the warning colour under 10%); the watcher's pid,
start and last 20 events from `watch.log`, each with how long ago it
happened (`2m ago`; the full time stays in the file) and its text in its
level's colour, wrapped under itself; each sous-chef; kitchn's version.

The watcher writes its events through `kitchn watch-log`, which keeps only
kitchn's own words: it strips URL user info and queries and replaces
anything named or shaped like a token, keeps the file `0600`, and moves it
to `watch.log.1` past 1 MB.

A project's board header starts with its views: Rex's pane title already
names the project. The board of every project keeps `kitchn all projects`.

Below 60 columns the header is `Tasks · Issues · Questions · More ›` with
More flush right (it names the view behind it, `More › Jobs`), a blank
line, then usage spread across the width, claude's at the left edge and
codex's flush right under More. A sous-chef that is not running adds a row
under usage, flush right in the warning colour: `○ sous-chef off` or
`? sous-chef unknown` (`? unknown` when even that does not fit); a running
one adds nothing. More opens a page with To-do, Jobs, Memory, Setup and
System, each one key (1-5) or one tap.

## `kitchn memory`

Today (`memory.rs`, `listing`): every file with its size in bytes, every
entry with its date and source first, proposals last with their ids.

```text
acme: /Users/dana/.kitchn-rex/projects/acme/memory
all.md (617 of 4096 bytes)
  - 2026-12-02 (owner): Run just check before anything is pushed.
  …
cook.md (197 of 4096 bytes)
  …
inspector.md (0 of 4096 bytes)
…
proposals (2)
  20261218-143000-3fa2c1 from acme-i37 (cook) for cook.md: pnpm e2e --repeat 3 catches …
```

Proposed:

```text
acme remembers 12 facts · 2 proposals wait for you

TO REVIEW
  3fa2c1  cook.md  pnpm e2e --repeat 3 catches the redirect flake before CI does.   #37  30m
  b07e9d  all.md   The gateway's burst tests need GATEWAY_FAKE_CLOCK=1.             #41  15m

ALL.MD                                                                    617 / 4096 B
  Run just check before anything is pushed.                          2026-12-02 owner
  …
COOK.MD                                                                   197 / 4096 B
  …
empty: inspector.md · expediter.md · commis.md · gardener.md · sous.md

next: kitchn memory accept 3fa2c1   (or reject)
```

Proposals first, by a short id the accept and reject commands also take
(the full id stays valid); the text first, its source after; empty files on
one line; the folder path only with `--path`.

## `kitchn dishwash`

Today (`dishwash.rs`, `preview_line`): one line per task, verbs padded to
eight columns, then `preview only; rerun with --confirm after the owner
approves` on stderr.

```text
keep    acme-i37: worker is working
keep    acme-i35: 3 commit(s) not on origin
keep    acme-i33: protected until you decide on it
release acme-i29: /Users/dana/.kitchn-rex/worktrees/acme/i29
release demo-plan: no worktree
preview only; rerun with --confirm after the owner approves
```

Proposed:

```text
2 can be released · 3 are kept   (preview: nothing was moved)

RELEASE                                          worktree
  #29   fix the csv header order                 ~/.kitchn-rex/worktrees/acme/i29
  plan  split the onboarding epic into issues    none
KEEP                                             why
  #37   fix the flaky login redirect test        still working
  #35   paginate the audit log endpoint          3 commits not on origin
  #33   upgrade tokio to 1.48                    protected until you decide

next: kitchn dishwash --confirm   (moves 1 worktree to ~/.kitchn-rex/trash;
      kitchn dishwash --restore <task> brings it back)
```

After `--confirm`, the summary reads `✓ released 2 · kept 3`, and each moved
worktree's restore command is listed once at the end instead of one stderr
line per task.

## Cost

One shared module for the summary line, aligned columns, glyphs, relative
ages and terminal-only colour (the board's `look.rs` already has the cut,
fit, age and colour rules to reuse), then one small change per command.
`status`, `next`, `memory` and `dishwash` need their rows grouped; the
others change only their wording. Each command's tests pin the plain
(non-terminal) output so scripts and agents keep working.
