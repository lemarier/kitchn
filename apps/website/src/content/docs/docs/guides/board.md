---
title: The board
description: The live view above the sous-chef, its views, the keys that drive them, and the status badge.
---

The board is a live view of one project: its tasks, its open issues, the
questions waiting for you, its memory and its settings. `kitchn new` opens it
above the sous-chef in the same Rex tab; the `boardShare` setting is how much
of the tab it takes (80% by default).

`kitchn board` opens a board for every project; `kitchn board <project>` for
one, by its checkout's folder name, such as `acme-web`. Quitting the board
leaves the agents running.

The top line names the project, the views with their counts (open tasks,
ready issues, open questions, pending memory), the sous-chefs, usage and
free disk. Below it the view; then a status line with
the last action's outcome; then the key bar, which lists the keys that work
on what is focused, and only those.

## Views

Tab (⇥), or `]` and `[` wherever no text is being typed, moves through the
views in this order; a click on a view's name opens it:

| View | Shows |
| --- | --- |
| Tasks | What needs you, what works and what settled, beside the focused item. |
| Issues | What `kitchn next` ranks: ready issues first, then the ones that wait and why. |
| Questions | Open questions for you, one at a time, with an answer box. |
| Memory | The project context, its memory files and the facts workers proposed. |
| Setup | Your settings, as a form. |

The Issues and Memory views belong to one project. On the board of every
project they point you to `kitchn board <project>`; starting a cook needs a
single project's board too.

## Tasks

The list has three groups, each with its count:

| Group | Holds |
| --- | --- |
| Needs you | A sous-chef's question to you, a failed cook, a cook blocked on you, finished work waiting to be pushed or opened as a pull request. Each decision shows once: a task a question is about shows as that question. |
| Working | Cooks cooking, being inspected or fixed, cooks asking their sous-chef, reviews. |
| Settled | Sound work, pull requests in review, finished tasks, and any task marked done (`kitchn done`) or whose pane tidy closed, whatever its last inspection said. Tasks dishwash released leave the board and `kitchn status`. |

The Tasks count in the header is the open tasks: settled ones are left
out. `kitchn status` groups tasks by the same rule.

Each line is a state glyph, the issue or pull request number, the title (a
written task shows its title) and when it was last heard from. `f` cycles
what shows: needs you and working, needs you only, or everything.

Beside the list is the focused item; below it when the pane is narrower than
100 columns. A question shows its text, what a yes would push, and its
numbered answers: a digit picks one (the digit after them types your own on
the Questions view) and Enter opens the [confirm box](#the-confirm-box). When
the pane is too short for all it would push, the branch and its counts stay
above the answers and Shift-↓ / Shift-↑ (or PgDn / PgUp) scroll the rest. A
task shows its pipeline, what it said last and does next, what it runs, its
report, inspection, pull request, branch and commits, and its activity.

| Key | Does |
| --- | --- |
| `n` | Start a cook: type an issue number, or what to do in words. In a workspace, start with the repository: `acme-web: fix the footer`. Enter starts it; Esc cancels. |
| ↑ ↓ or `j` `k` | Move through the list. |
| Enter | Answer the focused question, or open the focused task. |
| 1–9 | Pick an answer of the focused question. |
| `o` | Jump to the focused task's tab, or the tab that asked. |
| `g` | Ask the code host about the focused task's pull request again. |
| `/` | Search; Esc clears it. |
| `f` | Cycle what shows. |
| `r` | Refresh. |
| `q` | Quit the board (the agents keep running). |

An opened task takes its keys: `o`, `g`, `r` refreshes it and Esc goes back
to the list. On a narrow pane it takes the whole view.

A click selects what it lands on and does nothing more: a click on an answer
chooses it, and Enter opens the confirm box. While you type a new cook or a
search, or while the confirm box is open, clicks never reach the list. The
wheel moves through the list.

## Issues

The Issues view reads the code host off screen, so the board stays live while
it loads. Enter on a ready issue starts a cook for it (the board asks nothing
more: pressing Enter is your yes). Enter on a waiting issue says why it waits,
such as "blocked by #4". `r` reads the list again.

## Questions

The Questions view shows each open question for you: who asked
(`sous-chef · acme-web`, `cook #42`), the question, and the quick answers it
offered, a recommended one marked ★. ← → move between questions.

↑ ↓ pick a quick answer, and a digit picks one by number. The last row,
"type your own answer", opens with the digit after the options (or ↓ past
them, or a tap); a question without quick answers opens on it. There every
key types into your answer, and each question keeps its own draft.

### The confirm box

Enter does not send. It opens a confirm box that names the question and the
exact answer: `Answer Q2 with: push it`. Enter there sends it; Esc goes back
to your draft. If the window is too small to show the whole answer, the box
says so and Enter sends nothing until you make it bigger.

A sent question leaves the list at once. The answer is recorded, then typed
into the asking tab. When the question is about a push or a pull request, the
board also shows the commits and files that would go out.

On a quick answer, `a` shows the questions already answered, and back; `o`
jumps to the tab that asked; `q` quits; `[` `]` change views. While you type
your own answer the letters are text, so Ctrl-A, Ctrl-O and Ctrl-C do the
same (and are taps on the key bar).

See [Questions](/docs/guides/questions/) for how questions reach the board
and why each is answered once.

## Memory

The Memory view shows what every brief of this project carries: the
accepted [project context](/docs/guides/memory-and-context/) (and a new draft,
as a diff against it), each memory file with its entries, and the facts
workers proposed.

| Key | Does |
| --- | --- |
| Enter | Accept the selected proposal or context draft. A proposal its row cuts opens whole first; Enter there accepts it, any other key goes back. |
| `d` | Delete the selected entry, or reject a proposal or the context draft. `y` confirms; a context draft asks for the reason first. |
| `e` | Open the selected memory file in your editor. |
| `r` | Refresh. |

## Setup

The Setup view shows your settings and each station's agent and model, each
with where its value comes from (global, the project, or kitchn's default),
then the tools kitchn found and the code host's accounts. ↑ ↓ move between
fields, type to edit, ← → choose, Ctrl-S saves and Esc discards; the key bar
lists only what the focused field takes. Enter on a station opens its model
picker: ↑ ↓ or a click select, Enter confirms, Esc closes it.

## On a phone

On a screen narrower than the header (Rex on a phone held upright is about
44 columns), the views take a row of their own above the project's name,
with short names (`Q` for Questions, `Mem` for Memory) when the full ones do
not fit, so each one stays on screen. Usage, then the rest of the header's
right side, go first when space runs out. Below 60 columns the key bar shows
every key, on as many rows as it takes, the keys a tap can press first; a
message wraps onto up to three rows, and a line being typed keeps its end
in sight on two rows.

Taps are mouse clicks: a tap on a view opens it, a tap on a task, issue or
memory row or a Setup field selects it and does nothing more, and a tap on
a key in the key bar does what the key does, so Esc, Tab and the Ctrl keys
need no keyboard. Each half of a pair is its own tap: `↑` and `↓ move`, `←`
and `→ choose`, `⇧↓` and `↑ scroll`, `[` and `] views`. The wheel over a
question too long for its pane scrolls it. While an answer, a new cook, a
search or a Setup field takes typing, every key goes to it; a tap on "type
your own answer" opens it for typing. A key that sends or deletes takes no tap: a tap on
`⏎ answer` opens the confirm box as Enter does, but `⏎ send` in the box,
`y delete` and `y reject` act only from the keyboard.

## The status badge

The board tells Rex how the project is doing, and Rex shows a task icon and
a status badge on the board's pane, so you can see it from another tab. The
board reports one of three states:

| State | When |
| --- | --- |
| Needs you (blocked, with a question) | Something is under "Needs you". |
| Working | Something is under "Working" and nothing waits on you. |
| Idle | Nothing works and nothing waits. |

You come first: a board with a question for you reports "needs you" even
while cooks are working.
