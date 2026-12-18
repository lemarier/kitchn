# Board directions

Two redesigns of `kitchn board`, drawn by real rendering code over the same
demo house as the [audit](board-audit.md). Every screen exists at 120x36 and
200x50 under
[`crates/kitchn/tests/snapshots/board/`](../../crates/kitchn/tests/snapshots/board/)
(`direction-a/`, `direction-b/`, ten screens each). Every 120x36 frame is
inline below; the 200x50 ones are linked under each direction.

Open either one live:

```sh
kitchn board --demo --preview a   # the pass
kitchn board --demo --preview b   # the ticket rail
kitchn board --demo               # today's board, same house
```

Keys in a preview: `1`–`5` or Tab for sections, `j`/`k` to move, `f` to
cycle the filter, Enter to open, Esc to go back, `A` for all projects, `q`
to quit. Action keys (`p`, `c`, `o`, `n`, …) only say in the status line
what they would do: a preview reads nothing from kitchn's home and starts
nothing. The flags are hidden from `--help`.

## What both directions share

- **One accent, state colours by meaning.** Cyan for the selection, the
  current section and keys; magenta for what waits on the owner, red for
  failures, blue for work in progress, green for sound or done; dim for
  everything quiet. Only the terminal's named colours, so the palette
  follows a dark or a light theme.
- **Needs you means the owner.** A sous-chef's question to the owner, a
  failed task, a task blocked on a permission or trust prompt, a sound cook
  waiting for its push or pull request. A cook's question to its sous-chef
  and a finished cook awaiting inspection show as working, labelled ("asked
  its sous-chef", "done: inspection next"). Each decision counts once: the
  sous-chef's question about pushing #35 stands in for #35. The demo counts
  2 where today's board counts 4 different things (see the audit).
- **Written tasks by title.** A task with no issue shows its title, never
  `cook #?`.
- **No frame around empty space.** Headings and thin separators, not boxes
  the size of the pane; the only boxes left are A's working cards.
- **Empty states say what to do next, with the key.**
- **A status line of its own**, above the keys (`✓ answered the sous-chef`),
  and **a key bar with only the keys that act on the selected item**: Enter
  answers a question, `p` pushes a sound cook, `c` restarts a failed one,
  `o` and `g` only where a terminal or a pull request exist. The bar and the
  key handler read one table, and a test presses every listed key on every
  screen.
- **A push decision shows where the branch stands** (never pushed, or N
  commits ahead of its remote) and marks commits to reword.
- **Numbers right-aligned, ages relative and compact** (`4m`, `2h`, `3d`),
  long titles cut with an ellipsis.
- **Memory counted as facts plus proposals** (`12+2`), proposals listed
  first.
- **Setup as a table that says where each value comes from** (kitchn
  default, global, or the project, with the global value it overrides), the
  agent's default model as one `—` with a legend, keys once.

Nothing on today's board is dropped. The state counts become lane counts;
disk, the read's age, unreadable tasks, the sous-chefs (with `fresh`), usage
with its resets, every tab count, the filters, and every card and
preview field (stage and pipeline, inspection, ping and its age, next step,
report outcome, what waits, branch, agent) are all still there. The detail
adds commits and the diff size. Search keeps its `/` key; the previews
do not draw the search line.

## Direction A: the pass

The idea:

1. One screen in the order the owner works: what needs you, then who is
   cooking, then what is settled, folded to a line.
2. Working cooks are cards in a grid: title, agent, age, latest word, five
   dots of progress through cook, inspect, fix, ready, PR.
3. Sections are numbered in a left rail with their counts; usage and disk
   move to a quiet footer.

#### The board, default filter

`direction-a/tasks-cooking-120x36.txt`

```text
                   │
 kitchn            │  NEEDS YOU  2
 acme              │  ▌? sous-chef · acme                  cook #35 is sound. Push dana/paginate-t…   24m   ⏎ answer
                   │   ✗ #39  dark mode for the settings…  failed: restart or close it                 2h   ⏎ open
▌ 1 Pass         2 │
  2 Issues       3 │  WORKING  6
  3 Questions    2 │  ╭─────────────────────────────────────────────╮ ╭─────────────────────────────────────────────╮
  4 Memory    12+2 │  │ #44  export invoices as csv             12m │ │ rename the export settings page         38m │
  5 Setup          │  │ ? asked its sous-chef · claude        ●○○○○ │ │ ● done: inspection next · claude      ●●○○○ │
                   │  │ ↳ export endpoint drafted; asked which for… │ │ ↳ done: page renamed, old URL redirects     │
 sous-chef         │  ╰─────────────────────────────────────────────╯ ╰─────────────────────────────────────────────╯
  ● acme           │  ╭─────────────────────────────────────────────╮ ╭─────────────────────────────────────────────╮
                   │  │ #37  fix the flaky login redirect test   2m │ │ #41  add rate limiter to the api gatew…  1m │
 f active          │  │ ● fixing (round 2) · claude · revis…  ●●●○○ │ │ ● cooking · claude                    ●○○○○ │
                   │  │ ↳ fixing finding 2: the redirect waits on … │ │ ↳ limiter middleware wired into the router… │
                   │  ╰─────────────────────────────────────────────╯ ╰─────────────────────────────────────────────╯
                   │  ╭─────────────────────────────────────────────╮ ╭─────────────────────────────────────────────╮
                   │  │ #42  move billing webhooks onto the jo…  6m │ │ PR #118  review                          3m │
                   │  │ ● inspecting · codex                  ●●○○○ │ │ ● working · codex                           │
                   │  │ ↳ done: webhooks enqueue, worker retries w… │ │ ↳ reading the diff: 9 files, migrations fi… │
                   │  ╰─────────────────────────────────────────────╯ ╰─────────────────────────────────────────────╯
                   │
                   │  SETTLED  1   ◎ #33  upgrade tokio to 1 48   f shows them
                   │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
 claude 87% 5h · 62% wk · resets 16:35   codex 41% 5h · 96% wk · resets Sat 20:00         disk 182Gi free · read 0s ago

 ⏎ answer   ↑↓ move   n new cook   f filter   A all projects   1-5 sections   q quit
```

#### Needs you only (f)

`direction-a/tasks-needs-you-120x36.txt`

```text
                   │
 kitchn            │  NEEDS YOU  2
 acme              │  ▌? sous-chef · acme                  cook #35 is sound. Push dana/paginate-t…   24m   ⏎ answer
                   │   ✗ #39  dark mode for the settings…  failed: restart or close it                 2h   ⏎ open
▌ 1 Pass         2 │
  2 Issues       3 │  SETTLED  1   ◎ #33  upgrade tokio to 1 48   f shows them
  3 Questions    2 │
  4 Memory    12+2 │
  5 Setup          │
                   │
 sous-chef         │
  ● acme           │
                   │
 f needs you       │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
 claude 87% 5h · 62% wk · resets 16:35   codex 41% 5h · 96% wk · resets Sat 20:00         disk 182Gi free · read 0s ago

 ⏎ answer   ↑↓ move   n new cook   f filter   A all projects   1-5 sections   q quit
```

#### Everything, settled unfolded (f again)

`direction-a/tasks-all-120x36.txt`

```text
                   │
 kitchn            │  NEEDS YOU  2
 acme              │  ▌? sous-chef · acme                  cook #35 is sound. Push dana/paginate-t…   24m   ⏎ answer
                   │   ✗ #39  dark mode for the settings…  failed: restart or close it                 2h   ⏎ open
▌ 1 Pass         2 │
  2 Issues       3 │  WORKING  6
  3 Questions    2 │  ╭─────────────────────────────────────────────╮ ╭─────────────────────────────────────────────╮
  4 Memory    12+2 │  │ #44  export invoices as csv             12m │ │ rename the export settings page         38m │
  5 Setup          │  │ ? asked its sous-chef · claude        ●○○○○ │ │ ● done: inspection next · claude      ●●○○○ │
                   │  │ ↳ export endpoint drafted; asked which for… │ │ ↳ done: page renamed, old URL redirects     │
 sous-chef         │  ╰─────────────────────────────────────────────╯ ╰─────────────────────────────────────────────╯
  ● acme           │  ╭─────────────────────────────────────────────╮ ╭─────────────────────────────────────────────╮
                   │  │ #37  fix the flaky login redirect test   2m │ │ #41  add rate limiter to the api gatew…  1m │
 f everything      │  │ ● fixing (round 2) · claude · revis…  ●●●○○ │ │ ● cooking · claude                    ●○○○○ │
                   │  │ ↳ fixing finding 2: the redirect waits on … │ │ ↳ limiter middleware wired into the router… │
                   │  ╰─────────────────────────────────────────────╯ ╰─────────────────────────────────────────────╯
                   │  ╭─────────────────────────────────────────────╮ ╭─────────────────────────────────────────────╮
                   │  │ #42  move billing webhooks onto the jo…  6m │ │ PR #118  review                          3m │
                   │  │ ● inspecting · codex                  ●●○○○ │ │ ● working · codex                           │
                   │  │ ↳ done: webhooks enqueue, worker retries w… │ │ ↳ reading the diff: 9 files, migrations fi… │
                   │  ╰─────────────────────────────────────────────╯ ╰─────────────────────────────────────────────╯
                   │
                   │  SETTLED  1
                   │   ◎ #33  upgrade tokio to 1 48        PR #120                                                   4h
                   │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
 claude 87% 5h · 62% wk · resets 16:35   codex 41% 5h · 96% wk · resets Sat 20:00         disk 182Gi free · read 0s ago

 ⏎ answer   ↑↓ move   n new cook   f filter   A all projects   1-5 sections   q quit
```

#### A task opened (cook #37)

`direction-a/task-detail-120x36.txt`

```text
                   │
 kitchn            │  esc back to the pass
 acme              │
                   │  ● #37  fix the flaky login redirect test                             acme · claude · heard 2m ago
▌ 1 Pass         2 │  ✓ cook ━━ ✓ inspect ━━ ◉ fixing (round 2) ── ○ ready ── ○ PR
  2 Issues       3 │
  3 Questions    2 │  said      fixing finding 2: the redirect waits on the session cookie now  9m
  4 Memory    12+2 │  next      rerun the e2e suite three times
  5 Setup          │  running   Rerun the e2e suite three times  2m
                   │
 sous-chef         │  report    done at c0ffee12 · 41 lines
  ● acme           │            The redirect test waited on a fixed sleep; it now waits on the cookie.
                   │  inspected revise (2)
 f active          │  branch    dana/fix-the-flaky-login-redirect-test  +64 −41 in 4 files
                   │  commits   c0ffee1 fix(auth): wait for the session cookie
                   │            b4d2e91 test(auth): drop the fixed sleep
                   │  answered  Q1 Keep the old redirect helper for the admin app? → no, remove it
                   │
                   │  activity    2m › Running pnpm e2e --repeat 3
                   │              9m ● fixing finding 2: the redirect waits on the session cookie now
                   │             38m ◆ fix round 2 started
                   │             40m ◆ inspection: revise · 2 findings
                   │              1h ? Q1 answered by owner: no, remove it
                   │              1h ? Q1: Keep the old redirect helper for the admin app?
                   │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
 claude 87% 5h · 62% wk · resets 16:35   codex 41% 5h · 96% wk · resets Sat 20:00         disk 182Gi free · read 0s ago

 o its terminal   esc back   1-5 sections   q quit
```

#### Issues

`direction-a/issues-120x36.txt`

```text
                   │
 kitchn            │  READY TO COOK  3
 acme              │  ▌  #45  Retry failed webhook deliveries from the dashboard                    ready · part of #40
                   │     #48  Show the API key's rate limit in the response headers
  1 Pass         2 │     #50  Document the export formats for finance
▌ 2 Issues       3 │
  3 Questions    2 │  WAITING  4
  4 Memory    12+2 │     #46  Alert when the webhook queue backs up                                      blocked by #45
  5 Setup          │     #49  Audit log: filter by actor                                                 blocked by #35
                   │     #43  Remove the legacy session store                                              PR #121 open
 sous-chef         │     #40  Billing reliability                                              tracking issue: 0/3 done
  ● acme           │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
 claude 87% 5h · 62% wk · resets 16:35   codex 41% 5h · 96% wk · resets Sat 20:00         disk 182Gi free · read 0s ago

 ⏎ cook it   ↑↓ move   r refresh   1-5 sections   q quit
```

#### Questions, just after an answer

`direction-a/questions-120x36.txt`

```text
                   │
 kitchn            │  WAITING FOR AN ANSWER  2
 acme              │  ▌Q3  sous-chef · acme    cook #35 is sound. Push dana/paginate-the-audit-log-endpo…  to you   24m
                   │   Q1  cook #44            Which format does the invoice export need? Fina…  to its sous-chef   12m
  1 Pass         2 │    2 answered  ⌃a shows them
  2 Issues       3 │
▌ 3 Questions    2 │  ─────────────────────────────────────────────────────────────────────────────────────────────────
  4 Memory    12+2 │  Q3  sous-chef · acme                                                                asked 24m ago
  5 Setup          │
                   │  cook #35 is sound. Push dana/paginate-the-audit-log-endpoint (3 commits) and open its pull
 sous-chef         │  request?
  ● acme           │
                   │  a yes sends
                   │  dana/paginate-the-audit-log-endpoint
                   │  never pushed · 3 commits · 3 files · +246 −37
                   │    9c1e2a4 test(audit): cover cursor edges
                   │    51ab0f3 feat(audit): paginate with a cursor
                   │    e07d6c2 refactor(audit): split the query
                   │      +84  −31 src/audit/query.rs
                   │      +22   −6 src/audit/routes.rs
                   │     +140   −0 tests/audit_pages.rs
                   │
                   │    1 push and open the PR  recommended
                   │    2 not yet
                   │    3 type your own answer
                   │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
 claude 87% 5h · 62% wk · resets 16:35   codex 41% 5h · 96% wk · resets Sat 20:00         disk 182Gi free · read 0s ago
 ✓ answered the sous-chef
 ⏎ send   ↑↓ move   o its terminal   ⌃a answered   1-5 sections   q quit
```

#### Memory

`direction-a/memory-120x36.txt`

```text
                   │
 kitchn            │  TO REVIEW  2
 acme              │  ▌cook.md     pnpm e2e --repeat 3 catches the redirect flake before CI does.         acme-i37  30m
                   │   all.md      The gateway's burst tests need GATEWAY_FAKE_CLOCK=1.                   acme-i41  15m
  1 Pass         2 │
  2 Issues       3 │  FACTS  12
  3 Questions    2 │   all.md      9 facts                                                                 617 / 4096 B
▌ 4 Memory    12+2 │     Run just check before anything is pushed.                                   2026-12-02 · owner
  5 Setup          │     Conventional Commits; no AI attribution.                                    2026-12-02 · owner
                   │     The gateway crate owns rate limits; never the routes.                   2026-12-03 · sous-chef
 sous-chef         │     Billing tests need STRIPE_MOCK=1.                                       2026-12-04 · sous-chef
  ● acme           │     Use acme and demo in fixtures, never real customers.                        2026-12-06 · owner
                   │     Migrations go in their own commit.                                      2026-12-08 · sous-chef
                   │     The e2e suite is flaky under load: run it alone.                        2026-12-10 · sous-chef
                   │     Ask before touching the payments schema.                                    2026-12-12 · owner
                   │     Release notes live in CHANGELOG.md, newest first.                       2026-12-15 · sous-chef
                   │   cook.md     3 facts                                                                 197 / 4096 B
                   │     Ping at each milestone with --next.                                     2026-12-05 · sous-chef
                   │     Write the report before asking for an inspection.                       2026-12-09 · sous-chef
                   │     pnpm, never npm, in the web app.                                        2026-12-14 · sous-chef
                   │    empty: inspector.md · expediter.md · commis.md · gardener.md · sous.md
                   │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
 claude 87% 5h · 62% wk · resets 16:35   codex 41% 5h · 96% wk · resets Sat 20:00         disk 182Gi free · read 0s ago

 ⏎ accept   ↑↓ move   d reject   e edit file   1-5 sections   q quit
```

#### Setup

`direction-a/setup-120x36.txt`

```text
                   │
 kitchn            │  YOU
 acme              │    GitHub account  dana-acme                                                                global
                   │    Branch prefix   dana/                                                                    global
  1 Pass         2 │
  2 Issues       3 │  STATIONS            agent     model
  3 Questions    2 │    Sous-chef         claude    —                                                    kitchn default
  4 Memory    12+2 │    Cook              codex     gpt-6-sol                              acme (global: claude sonnet)
▌ 5 Setup          │    Inspector         codex     —                                                            global
                   │    Expediter         codex     —                                                    kitchn default
 sous-chef         │    Commis            claude    —                                                    kitchn default
  ● acme           │    Gardener          claude    —                                                    kitchn default
                   │    — the agent's own default model; the inspector takes the agent that did not write it
                   │
                   │  TOOLS  all found
                   │    ✓ rex  ✓ git  ✓ gh  ✓ claude  ✓ codex
                   │
                   │  GITHUB ACCOUNTS  2
                   │    ● dana-acme  gh's active account
                   │    ○ dana-personal
                   │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
 claude 87% 5h · 62% wk · resets 16:35   codex 41% 5h · 96% wk · resets Sat 20:00         disk 182Gi free · read 0s ago

 ⏎ edit   ←→ agent   ⌃s save   esc discard   1-5 sections   q quit
```

#### A project with nothing yet

`direction-a/tasks-empty-120x36.txt`

```text
                   │
 kitchn            │  Nothing needs you and nothing is cooking.
 acme              │
                   │  n  cook an issue or a written task
▌ 1 Pass         0 │  2  Issues: 3 ready to cook
  2 Issues       3 │
  3 Questions    2 │
  4 Memory    12+2 │
  5 Setup          │
                   │
 sous-chef         │
  ● acme           │
                   │
 f active          │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
                   │
 claude 87% 5h · 62% wk · resets 16:35   codex 41% 5h · 96% wk · resets Sat 20:00         disk 182Gi free · read 0s ago

 n new cook   2 issues   A all projects   1-5 sections   q quit
```

#### All projects (A)

`direction-a/all-projects-120x36.txt`

```text
                   │
 kitchn            │  NEEDS YOU  3
 all projects      │  ▌? sous-chef · demo                  The onboarding plan has 6 issues. Start…   48m   ⏎ answer
                   │   ? sous-chef · acme                  cook #35 is sound. Push dana/paginate-t…   24m   ⏎ answer
▌ 1 Pass         3 │   ✗ acme #39  dark mode for the set…  failed: restart or close it                 2h   ⏎ open
  2 Issues         │
  3 Questions    3 │  WORKING  7
  4 Memory         │  ╭─────────────────────────────────────────────╮ ╭─────────────────────────────────────────────╮
  5 Setup          │  │ acme #44  export invoices as csv        12m │ │ acme rename the export settings page    38m │
                   │  │ ? asked its sous-chef · claude        ●○○○○ │ │ ● done: inspection next · claude      ●●○○○ │
 sous-chef         │  │ ↳ export endpoint drafted; asked which for… │ │ ↳ done: page renamed, old URL redirects     │
  ● acme           │  ╰─────────────────────────────────────────────╯ ╰─────────────────────────────────────────────╯
  ● demo fresh     │  ╭─────────────────────────────────────────────╮ ╭─────────────────────────────────────────────╮
                   │  │ acme #37  fix the flaky login redirect…  2m │ │ acme #41  add rate limiter to the api …  1m │
 f everything      │  │ ● fixing (round 2) · claude · revis…  ●●●○○ │ │ ● cooking · claude                    ●○○○○ │
                   │  │ ↳ fixing finding 2: the redirect waits on … │ │ ↳ limiter middleware wired into the router… │
                   │  ╰─────────────────────────────────────────────╯ ╰─────────────────────────────────────────────╯
                   │  ╭─────────────────────────────────────────────╮ ╭─────────────────────────────────────────────╮
                   │  │ acme #42  move billing webhooks onto t…  6m │ │ demo #7  onboarding checklist copy          │
                   │  │ ● inspecting · codex                  ●●○○○ │ │ ◌ starting · claude                   ●○○○○ │
                   │  │ ↳ done: webhooks enqueue, worker retries w… │ │ ↳ nothing heard yet                         │
                   │  ╰─────────────────────────────────────────────╯ ╰─────────────────────────────────────────────╯
                   │  ╭─────────────────────────────────────────────╮
                   │  │ acme PR #118  review                     3m │
                   │  │ ● working · codex                           │
                   │  │ ↳ reading the diff: 9 files, migrations fi… │
                   │  ╰─────────────────────────────────────────────╯
                   │
                   │  SETTLED  2
                   │   ◎ acme #33  upgrade tokio to 1 48   PR #120                                                   4h
                   │   ✓ demo split the onboarding epic …  done                                                      1h
                   │
                   │
 claude 87% 5h · 62% wk · resets 16:35   codex 41% 5h · 96% wk · resets Sat 20:00         disk 182Gi free · read 0s ago

 ⏎ answer   ↑↓ move   n new cook   f filter   A acme   1-5 sections   q quit
```

At 200x50: [tasks-cooking](../../crates/kitchn/tests/snapshots/board/direction-a/tasks-cooking-200x50.txt), [tasks-needs-you](../../crates/kitchn/tests/snapshots/board/direction-a/tasks-needs-you-200x50.txt), [tasks-all](../../crates/kitchn/tests/snapshots/board/direction-a/tasks-all-200x50.txt), [task-detail](../../crates/kitchn/tests/snapshots/board/direction-a/task-detail-200x50.txt), [issues](../../crates/kitchn/tests/snapshots/board/direction-a/issues-200x50.txt), [questions](../../crates/kitchn/tests/snapshots/board/direction-a/questions-200x50.txt), [memory](../../crates/kitchn/tests/snapshots/board/direction-a/memory-200x50.txt), [setup](../../crates/kitchn/tests/snapshots/board/direction-a/setup-200x50.txt), [tasks-empty](../../crates/kitchn/tests/snapshots/board/direction-a/tasks-empty-200x50.txt), [all-projects](../../crates/kitchn/tests/snapshots/board/direction-a/all-projects-200x50.txt).

### What A costs to build

- The rail, the needs-you strip, the card grid and the folded settled line
  (`board/pass.rs`, about 570 lines here) replace `draw_head`, `draw_tasks`,
  `card` and `draw_preview`, plus their click areas.
- New: a full-screen task view behind Enter, built on the shared detail
  (`board/look.rs`) and fed by `Detail::read`, which exists.
- Cards cost 5 rows: past 12 working cooks the grid scrolls, and at 80
  columns it is one card wide. It needs a scroll rule and a narrow layout
  (strip and one-line rows) that the preview does not have yet.
- The `p` key (push and open a pull request from the board) does not exist
  today: it needs the push question's flow behind an owner's yes.
- Roughly three cook tasks: the pass and rail; the detail view and keys;
  narrow panes, mouse and search.

## Direction B: the ticket rail

The idea:

1. Two panes: on the left, every item on one line, grouped into needs you,
   working and settled, with counts and a coloured glyph; on the right, the
   selected item's whole story.
2. The detail leads with what the owner must do, then the latest word and
   next step, the report, inspection, branch with diff size, commits,
   answered questions and activity; the keys for that item below.
3. The header is one line: sections with their counts, sous-chefs, usage at
   the detail that fits, disk.

#### The board, default filter

`direction-b/tasks-cooking-120x36.txt`

```text
 kitchn acme    Tasks 2  Issues 3  Questions 2  Memory 12+2  Setup    ● acme   claude 87% 5h   codex 96% wk  182Gi free
────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────
                                                │
 NEEDS YOU                                    2 │ Q3  sous-chef · acme                                    asked 24m ago
 ▌? Q3  cook #35 is sound. Push dana/pag…   24m │
  ✗ #39   dark mode for the settings page    2h │ cook #35 is sound. Push dana/paginate-the-audit-log-endpoint (3
                                                │ commits) and open its pull request?
 WORKING                                      6 │
  ? #44   export invoices as csv            12m │ a yes sends
  ● rename the export settings page         38m │ dana/paginate-the-audit-log-endpoint
  ● #37   fix the flaky login redirect t…    2m │ never pushed · 3 commits · 3 files · +246 −37
  ● #41   add rate limiter to the api ga…    1m │   9c1e2a4 test(audit): cover cursor edges
  ● #42   move billing webhooks onto the…    6m │   51ab0f3 feat(audit): paginate with a cursor
  ● PR #118 review                           3m │   e07d6c2 refactor(audit): split the query
                                                │     +84  −31 src/audit/query.rs
 SETTLED  f shows                             1 │     +22   −6 src/audit/routes.rs
                                                │    +140   −0 tests/audit_pages.rs
                                                │
                                                │   1 push and open the PR  recommended
                                                │   2 not yet
                                                │   3 type your own answer
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │

 ⏎ answer   ↑↓ move   n new cook   f filter   A all projects   1-5 sections   q quit
```

#### Needs you only (f)

`direction-b/tasks-needs-you-120x36.txt`

```text
 kitchn acme    Tasks 2  Issues 3  Questions 2  Memory 12+2  Setup    ● acme   claude 87% 5h   codex 96% wk  182Gi free
────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────
                                                │
 NEEDS YOU                                    2 │ Q3  sous-chef · acme                                    asked 24m ago
 ▌? Q3  cook #35 is sound. Push dana/pag…   24m │
  ✗ #39   dark mode for the settings page    2h │ cook #35 is sound. Push dana/paginate-the-audit-log-endpoint (3
                                                │ commits) and open its pull request?
 SETTLED  f shows                             1 │
                                                │ a yes sends
                                                │ dana/paginate-the-audit-log-endpoint
                                                │ never pushed · 3 commits · 3 files · +246 −37
                                                │   9c1e2a4 test(audit): cover cursor edges
                                                │   51ab0f3 feat(audit): paginate with a cursor
                                                │   e07d6c2 refactor(audit): split the query
                                                │     +84  −31 src/audit/query.rs
                                                │     +22   −6 src/audit/routes.rs
                                                │    +140   −0 tests/audit_pages.rs
                                                │
                                                │   1 push and open the PR  recommended
                                                │   2 not yet
                                                │   3 type your own answer
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │

 ⏎ answer   ↑↓ move   n new cook   f filter   A all projects   1-5 sections   q quit
```

#### Everything, settled unfolded (f again)

`direction-b/tasks-all-120x36.txt`

```text
 kitchn acme    Tasks 2  Issues 3  Questions 2  Memory 12+2  Setup    ● acme   claude 87% 5h   codex 96% wk  182Gi free
────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────
                                                │
 NEEDS YOU                                    2 │ Q3  sous-chef · acme                                    asked 24m ago
 ▌? Q3  cook #35 is sound. Push dana/pag…   24m │
  ✗ #39   dark mode for the settings page    2h │ cook #35 is sound. Push dana/paginate-the-audit-log-endpoint (3
                                                │ commits) and open its pull request?
 WORKING                                      6 │
  ? #44   export invoices as csv            12m │ a yes sends
  ● rename the export settings page         38m │ dana/paginate-the-audit-log-endpoint
  ● #37   fix the flaky login redirect t…    2m │ never pushed · 3 commits · 3 files · +246 −37
  ● #41   add rate limiter to the api ga…    1m │   9c1e2a4 test(audit): cover cursor edges
  ● #42   move billing webhooks onto the…    6m │   51ab0f3 feat(audit): paginate with a cursor
  ● PR #118 review                           3m │   e07d6c2 refactor(audit): split the query
                                                │     +84  −31 src/audit/query.rs
 SETTLED                                      1 │     +22   −6 src/audit/routes.rs
  ◎ #33   upgrade tokio to 1 48              4h │    +140   −0 tests/audit_pages.rs
                                                │
                                                │   1 push and open the PR  recommended
                                                │   2 not yet
                                                │   3 type your own answer
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │

 ⏎ answer   ↑↓ move   n new cook   f filter   A all projects   1-5 sections   q quit
```

#### A task opened (cook #37)

`direction-b/task-detail-120x36.txt`

```text
 kitchn acme    Tasks 2  Issues 3  Questions 2  Memory 12+2  Setup    ● acme   claude 87% 5h   codex 96% wk  182Gi free
────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────
                                                │
 NEEDS YOU                                    2 │ ● #37  fix the flaky login redirect te…  acme · claude · heard 2m ago
  ? Q3  cook #35 is sound. Push dana/pag…   24m │ ✓ cook ━━ ✓ inspect ━━ ◉ fixing (round 2) ── ○ ready ── ○ PR
  ✗ #39   dark mode for the settings page    2h │
                                                │ said      fixing finding 2: the redirect waits on the session …  9m
 WORKING                                      6 │ next      rerun the e2e suite three times
  ? #44   export invoices as csv            12m │ running   Rerun the e2e suite three times  2m
  ● rename the export settings page         38m │
 ▌● #37   fix the flaky login redirect t…    2m │ report    done at c0ffee12 · 41 lines
  ● #41   add rate limiter to the api ga…    1m │           The redirect test waited on a fixed sleep; it now waits on…
  ● #42   move billing webhooks onto the…    6m │ inspected revise (2)
  ● PR #118 review                           3m │ branch    dana/fix-the-flaky-login-redirect-…  +64 −41 in 4 files
                                                │ commits   c0ffee1 fix(auth): wait for the session cookie
 SETTLED  f shows                             1 │           b4d2e91 test(auth): drop the fixed sleep
                                                │ answered  Q1 Keep the old redirect helper for the ad… → no, remove it
                                                │
                                                │ activity    2m › Running pnpm e2e --repeat 3
                                                │             9m ● fixing finding 2: the redirect waits on the session…
                                                │            38m ◆ fix round 2 started
                                                │            40m ◆ inspection: revise · 2 findings
                                                │             1h ? Q1 answered by owner: no, remove it
                                                │             1h ? Q1: Keep the old redirect helper for the admin app?
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │

 o its terminal   esc back   1-5 sections   q quit
```

#### Issues

`direction-b/issues-120x36.txt`

```text
 kitchn acme    Tasks 2  Issues 3  Questions 2  Memory 12+2  Setup    ● acme   claude 87% 5h   codex 96% wk  182Gi free
────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────
                                                │
 READY TO COOK  3                               │ #45  Retry failed webhook deliveries from the dashboard
 ▌  #45  Retry failed webhook deliveries fro…   │
    #48  Show the API key's rate limit in th…   │ state     ready to cook
    #50  Document the export formats for fin…   │ why       ready · part of #40
                                                │
 WAITING  4                                     │ ⏎ starts a cook on #45
    #46  Alert when the webhook queue backs …   │
    #49  Audit log: filter by actor             │
    #43  Remove the legacy session store        │
    #40  Billing reliability                    │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │

 ⏎ cook it   ↑↓ move   r refresh   1-5 sections   q quit
```

#### Questions, just after an answer

`direction-b/questions-120x36.txt`

```text
 kitchn acme    Tasks 2  Issues 3  Questions 2  Memory 12+2  Setup    ● acme   claude 87% 5h   codex 96% wk  182Gi free
────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────
                                                │
 WAITING                                      2 │ Q3  sous-chef · acme                                    asked 24m ago
 ▌? Q3 sous-chef · acme              → you  24m │
     cook #35 is sound. Push dana/paginate-the… │ cook #35 is sound. Push dana/paginate-the-audit-log-endpoint (3
  ? Q1 cook #44                     → sous  12m │ commits) and open its pull request?
     Which format does the invoice export need… │
                                                │ a yes sends
 ANSWERED  ⌃a shows                           2 │ dana/paginate-the-audit-log-endpoint
                                                │ never pushed · 3 commits · 3 files · +246 −37
                                                │   9c1e2a4 test(audit): cover cursor edges
                                                │   51ab0f3 feat(audit): paginate with a cursor
                                                │   e07d6c2 refactor(audit): split the query
                                                │     +84  −31 src/audit/query.rs
                                                │     +22   −6 src/audit/routes.rs
                                                │    +140   −0 tests/audit_pages.rs
                                                │
                                                │   1 push and open the PR  recommended
                                                │   2 not yet
                                                │   3 type your own answer
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
 ✓ answered the sous-chef
 ⏎ send   ↑↓ move   o its terminal   ⌃a answered   1-5 sections   q quit
```

#### Memory

`direction-b/memory-120x36.txt`

```text
 kitchn acme    Tasks 2  Issues 3  Questions 2  Memory 12+2  Setup    ● acme   claude 87% 5h   codex 96% wk  182Gi free
────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────
                                                │
 TO REVIEW                                    2 │ Proposed fact
 ▌+ pnpm e2e --repeat 3 catches the redi…   30m │
  + The gateway's burst tests need GATEW…   15m │ pnpm e2e --repeat 3 catches the redirect flake before CI does.
                                                │
 FACTS                                       12 │ goes in   cook.md
    all.md                           9 ·  617 B │ from      acme-i37 (cook)
    cook.md                          3 ·  197 B │ proposed  30m ago
   empty: inspector.md · expediter.md · commis… │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │

 ⏎ accept   ↑↓ move   d reject   e edit file   1-5 sections   q quit
```

#### Setup

`direction-b/setup-120x36.txt`

```text
 kitchn acme    Tasks 2  Issues 3  Questions 2  Memory 12+2  Setup    ● acme   claude 87% 5h   codex 96% wk  182Gi free
────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────
  YOU
    GitHub account  dana-acme                                                                                   global
    Branch prefix   dana/                                                                                       global

  STATIONS            agent     model
    Sous-chef         claude    —                                                                       kitchn default
    Cook              codex     gpt-6-sol                                                 acme (global: claude sonnet)
    Inspector         codex     —                                                                               global
    Expediter         codex     —                                                                       kitchn default
    Commis            claude    —                                                                       kitchn default
    Gardener          claude    —                                                                       kitchn default
    — the agent's own default model; the inspector takes the agent that did not write it

  TOOLS  all found
    ✓ rex  ✓ git  ✓ gh  ✓ claude  ✓ codex

  GITHUB ACCOUNTS  2
    ● dana-acme  gh's active account
    ○ dana-personal














 ⏎ edit   ←→ agent   ⌃s save   esc discard   1-5 sections   q quit
```

#### A project with nothing yet

`direction-b/tasks-empty-120x36.txt`

```text
 kitchn acme    Tasks   Issues 3  Questions 2  Memory 12+2  Setup     ● acme   claude 87% 5h   codex 96% wk  182Gi free
────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────
  Nothing needs you and nothing is cooking.

  n  cook an issue or a written task
  2  Issues: 3 ready to cook





























 n new cook   2 issues   A all projects   1-5 sections   q quit
```

#### All projects (A)

`direction-b/all-projects-120x36.txt`

```text
 kitchn all projects    Tasks 3  Issues   Questions 3  Memory   Setup     sous ●●   claude 87% 5h   codex 96% wk  182Gi
────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────
                                                │
 NEEDS YOU                                    3 │ Q1  sous-chef · demo                                    asked 48m ago
 ▌? Q1  The onboarding plan has 6 issues…   48m │
  ? Q3  cook #35 is sound. Push dana/pag…   24m │ The onboarding plan has 6 issues. Start cooks on the 2 that are ready
  ✗ acme #39   dark mode for the setting…    2h │ now?
                                                │
 WORKING                                      7 │   1 type your own answer
  ? acme #44   export invoices as csv       12m │
  ● acme rename the export settings page    38m │
  ● acme #37   fix the flaky login redir…    2m │
  ● acme #41   add rate limiter to the a…    1m │
  ● acme #42   move billing webhooks ont…    6m │
  ◌ demo #7    onboarding checklist copy        │
  ● acme PR #118 review                      3m │
                                                │
 SETTLED                                      2 │
  ◎ acme #33   upgrade tokio to 1 48         4h │
  ✓ demo split the onboarding epic into …    1h │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │
                                                │

 ⏎ answer   ↑↓ move   n new cook   f filter   A acme   1-5 sections   q quit
```

At 200x50: [tasks-cooking](../../crates/kitchn/tests/snapshots/board/direction-b/tasks-cooking-200x50.txt), [tasks-needs-you](../../crates/kitchn/tests/snapshots/board/direction-b/tasks-needs-you-200x50.txt), [tasks-all](../../crates/kitchn/tests/snapshots/board/direction-b/tasks-all-200x50.txt), [task-detail](../../crates/kitchn/tests/snapshots/board/direction-b/task-detail-200x50.txt), [issues](../../crates/kitchn/tests/snapshots/board/direction-b/issues-200x50.txt), [questions](../../crates/kitchn/tests/snapshots/board/direction-b/questions-200x50.txt), [memory](../../crates/kitchn/tests/snapshots/board/direction-b/memory-200x50.txt), [setup](../../crates/kitchn/tests/snapshots/board/direction-b/setup-200x50.txt), [tasks-empty](../../crates/kitchn/tests/snapshots/board/direction-b/tasks-empty-200x50.txt), [all-projects](../../crates/kitchn/tests/snapshots/board/direction-b/all-projects-200x50.txt).

### What B costs to build

- Close to today's wide layout (cards beside a preview), so it replaces
  `draw_head`, `draw_tasks`, `card` and `draw_preview` with one-line rows and
  the shared detail (`board/rail.rs`, about 630 lines here, much of it the
  Issues, Questions and Memory panes).
- The detail pane needs `Detail::read` for the selected task as it moves; it
  reads files and asks Rex, so it has to stay off the UI thread as the
  detail view does today, with a short debounce.
- One line per task fits about 25 tasks at 36 rows; past that the list
  scrolls with the selection, as the preview's list already does.
  Under 100 columns the list takes the whole width and Enter opens the
  detail, as today's narrow board does.
- The same missing `p` action as A.
- Roughly two cook tasks: the list, header and detail; then the Issues,
  Questions and Memory panes and the narrow layout.

## Recommendation

**Direction B**, with A's lane order. It answers "what needs me" in the
first rows of the list as A does, but keeps the detail on screen, scales
from 3 tasks to 25 without changing shape, and builds on the layout the
owner already uses at 120 columns, so it costs less and breaks less. A's
cards read well with five cooks and poorly with fifteen; A's rail is worth
keeping only if the owner wants sections always visible on tall panes.
