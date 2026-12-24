# Board audit

What `kitchn board` showed before its redesign, view by view, and what got
in the way of the owner. Every frame was drawn by the board's own code over
a fixed demo house and kept as text under
`crates/kitchn/tests/snapshots/board/current/`, at 120x36 and 200x50.

The redesign replaced that board with direction B of
[the directions](board-directions.md), and the old frames with the live
board's own under
[`crates/kitchn/tests/snapshots/board/`](../../crates/kitchn/tests/snapshots/board/).
The frames quoted here are in git history (commit 71ec39df). `kitchn board
--demo` now opens the redesigned board over the same house.

## The demo house

Two projects, `acme` and `demo`, with the clock fixed at 2026-12-18 15:00
UTC:

- acme: cook #41 cooking, #42 being inspected, #37 in fix round 2, #44
  waiting on an answer from its sous-chef, #39 failed, #35 sound with 3
  unpushed commits, #33 with pull request #120 in review, a written task
  (no issue) finished and not yet inspected, and a review of PR #118.
- demo: cook #7 starting, a finished plan.
- Questions: the acme sous-chef asks the owner whether to push #35; cook #44
  asks its sous-chef which export format; the demo sous-chef asks whether to
  start two cooks. Two answered questions.
- Issues: three ready, two blocked by another issue, one with an open pull
  request, one tracking issue.
- Memory: 12 facts in `all.md` and `cook.md`, 2 proposals waiting.
- Usage: Claude at 87% of its 5-hour window, Codex at 96% of its week.

The fixture lives in `crates/kitchn/src/board/demo.rs`. It uses only the
names `acme` and `demo`.

## What "Needs you" counts today

The Tasks tab's Needs you filter, which the Rex badge also counts
(`Snapshot::status`), keeps a task when:

1. it is blocked for any reason, including `Blocked("question")`: a cook
   asking its sous-chef;
2. it is a cook that failed;
3. it is a finished cook, not closed by hand, with commits GitHub does not
   have, or with no pull request (`Waiting::Push` or `Waiting::Pr`), at any
   stage, inspected or not.

The sous-chef's own questions to the owner add to the badge but never show
under Needs you.

In the demo that gives 4, and only 2 of them are the owner's to act on:

| Counted today | The owner's to act on? |
| --- | --- |
| cook #44, asking its sous-chef which format | No: its sous-chef answers first |
| cook #39, failed | Yes |
| cook #35, sound, 3 commits to push | Yes |
| the written task, finished, not inspected | No: kitchn inspects it next |
| the acme sous-chef's push question | Yes, but it is not listed |

Both directions count only the owner's actions: a sous-chef's question to
the owner, a failed task, a task blocked on a permission or trust prompt,
a sound cook waiting for a push or pull request; and each decision counts
once: a question about a task stands in for that task. That gives 2 here
(the push question, which stands for #35, and the failed #39), and 3 on the
all-projects board with the demo sous-chef's question. A cook's
question to its sous-chef and a finished cook awaiting inspection stay with
the working tasks, marked as such.

## Across every view

Ranked by how much each costs the owner.

1. **Nothing says what needs the owner first.** The header is two lines of
   equal weight: state counts, disk, refresh age, sous-chef, then Claude's
   and Codex's usage. The one number that matters, how many things wait on
   the owner, is not in it. Usage near its limit (Codex at 96%) is the same
   dim grey as disk space.
2. **"Needs you" is wrong in both directions** (above): it counts two things
   the owner cannot act on and misses the owner's own question.
3. **Written tasks read as `cook #?`.** A task cooked from text has no issue
   number, and every card, the preview title and the all-projects list call
   it `cook #?`. Its title, from its branch, is on the line below.
4. **The key bar mixes a message with keys.** After answering:
   `answered the sous-chef   ⏎ send · ↑↓ choose · …`. The message stays
   until the next key and pushes keys out on narrow panes.
5. **Tabs read as plain text.** The active tab is reversed, the others dim;
   counts in parentheses mean different things per tab. `Memory (2)` counts
   proposals while the project holds 12 facts; `Tasks (9)` counts every task.
6. **Full-screen borders around empty space.** Every view is one rounded box
   the height of the pane. The Cooking list at 120x36 fills 15 of its 30 rows;
   the empty Tasks view is a 3-row message inside a 32-row frame (at 200x50,
   46 rows).
7. **Ages and numbers don't line up.** Ages read `12m ago`, `2h 04m ago`,
   `4h 10m ago`, at different columns; numbers are left-aligned.

## Tasks (Cooking, Needs you, All)

`current/tasks-cooking-*.txt`, `tasks-needs-you-*`, `tasks-all-*`

What the owner needs first: what waits on them, then which cooks are moving
and which are stuck.

What gets in the way, ranked:

1. The filters are a title on the box (`Cooking 5 · Needs you 4 · All 9`):
   the owner has to switch to see failed and finished work, and Cooking
   hides the failed #39 and the ready #35.
2. Cards take 4 rows each, so 8 fit at 120x36: under All, the 9th task
   (PR #118) is off screen with no sign, and 3 of 11 on the all-projects
   board.
3. A card's first line overflows when an inspection is shown:
   `cook #37  ● fixing (round 2)  inspection revise (2)2m ag` (cut, at
   120x36), `cook #33 · acme  ● PR #120  inspection sound (2)4h 10m a`.
4. The preview repeats the card (title, latest word) and its last line,
   `⏎ full detail · o its terminal`, repeats the key bar.
5. Titles come from branch names and lose punctuation: `upgrade tokio to 1 48`.
6. The selected card is marked by a cyan bar and cyan name only; the preview
   pane gives no sign it follows the selection.

## Task detail

`current/task-detail-*.txt`

What the owner needs first: where the cook stands, what it said last, what
it waits on, its result.

1. Four bordered boxes (now, result, activity, running) at fixed heights:
   at 120x36 the result box is 20 rows for 7 lines of text, and the report's
   gist wraps mid-word into the box's left edge
   (`fixed sleep; it now waits on the co…`).
2. The pipeline strip's current stage is padded with spaces
   (`cook → inspect →  fixing (round 2)  → ready → PR`); done and future
   steps differ only by colour.
3. "heard from 2m ago", "9m ago", "(2m ago)" are three formats on one screen.
4. No commits, diff size or branch state: the owner has to open the
   terminal to see what the cook changed.

## Issues

`current/issues-*.txt`

What the owner needs first: which issues can be cooked now.

1. Fine at both sizes: ready first, the reason right-aligned. The best view
   today.
2. The box title (`Ready 3 · Waiting 4`) repeats the group headings.
3. The header's `Issues (3)` count, ready issues, is not explained anywhere.

## Questions

`current/questions-*.txt`

What the owner needs first: the questions addressed to them, then what a yes
would send.

1. Questions to the owner and questions from a cook to its sous-chef are in
   one list with no difference; the owner answers the sous-chef's work.
2. The list rows are cut at the box edge without an ellipsis
   (`and open its pull r`).
3. The status message shares the key bar (above).
4. The push preview is good: commits, files, sizes. Its diff numbers are
   right-aligned but not in a column with the paths.

## Memory

`current/memory-*.txt`

What the owner needs first: the proposals waiting for a yes or no.

1. Proposals are last, below every fact and five empty file headings; at
   120x36 they sit on rows 21 and 22 of 22.
2. The tab says `Memory (2)`: the proposals, read as the size of memory.
3. Each fact repeats its date and source in front of the text
   (`- 2026-12-02 (owner): …`); the text, the part that matters, starts at a
   different column on each line.
4. Proposal ids (`20261218-143000-3fa2c1`) take 23 columns of every row.
5. Empty files take a row each (`inspector.md  0 / 4096 bytes`).

## Setup

`current/setup-*.txt`

What the owner needs first: which agent and model each station uses, and
where that comes from.

1. "default model" five times: the model column says the same thing on every
   unset station instead of once.
2. Keys twice: the form's own line
   (`↑↓ move · type to edit · ←→/space choose · ctrl-s save · esc discard ·
   ⇥ other tabs`) and the board's key bar under it.
3. The form is a centred card, at most 104x29: at 200x50 it uses half the
   width, and both sizes keep 3 to 10 blank rows around it.
4. `Branch prefix  dana/fix-login`: the example (`fix-login`, dimmed) reads as
   part of the value in text and on terminals with a weak dim.
5. `overrides global` says that a project value differs but not what the
   global one is.

## All projects

`current/all-projects-*.txt`

What the owner needs first: which project needs them.

1. The project is a suffix after the task (`cook #44 · acme`), so the eye
   can't group by project.
2. The same filter problem as Tasks, with 11 tasks: at 120x36 the last three
   are off screen.
3. `n needs a project` takes a key bar slot to say a key does not work.
4. It reads no project's issues or memory, so `Memory (0)` reads as an empty
   memory rather than "pick a project". The frames show exactly that: the
   demo loads only what the live all-projects board loads.

## Empty project

`current/tasks-empty-*.txt`

What the owner needs first: how to start.

1. One sentence centred in a box the size of the pane.
2. It does not mention the 3 ready issues the Issues tab already has.
3. The header still shows `0 working  0 done  0 failed  0 blocked`.
