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

The bottom line always lists the keys that work where you are, and only
those: a key shows when pressing it would do something.

## Views

Tab (⇥) moves through the views in this order:

| View | Shows |
| --- | --- |
| Tasks | Open tasks and their stage. |
| Issues | What `kitchn next` ranks: ready issues first, then the ones that wait and why. |
| Questions | Open questions for you, one at a time, with an answer box. |
| Memory | The project context, its memory files and the facts workers proposed. |
| Setup | Your settings, as a form. |

The Issues and Memory views belong to one project. On the board of every
project they point you to `kitchn board <project>`; starting a cook needs a
single project's board too.

## Tasks

Each row is an open task and its stage. A cook moves through cooking,
inspecting, revise or fixing, ready, and pull request; a cook waiting on an
answer shows that too.

`f` cycles three filters:

| Filter | Shows |
| --- | --- |
| Cooking | Tasks running, or waiting on a question. |
| Needs you | Cooks that finished or failed (decide: pull request, fix, close), and ones that wait on you. |
| All | Everything open. |

| Key | Does |
| --- | --- |
| `n` | Start a cook: type an issue number, or what to do in words. In a workspace, start with the repository: `acme-web: fix the footer`. Enter starts it; Esc cancels. |
| ↑ ↓ or `j` `k` | Select a task. |
| Enter | Open the task's details. |
| `o` | Jump to the task's tab. |
| `/` | Search; Esc clears it. |
| `f` | Cycle the filter. |
| `r` | Refresh. |
| `q` | Quit the board (the agents keep running). |

The details show the task's stage, facts, report, questions, activity feed
and latest screen. There, `o` jumps to its tab, `g` asks the code host about
its pull request again, `r` refreshes and Esc goes back to the list.

## Issues

The Issues view reads the code host off screen, so the board stays live while
it loads. Enter on a ready issue starts a cook for it (the board asks nothing
more: pressing Enter is your yes). Enter on a waiting issue says why it waits,
such as "blocked by #4". `r` reads the list again.

## Questions

The Questions view shows each open question for you: who asked
(`sous-chef · acme-web`, `cook #42`), the question, and the quick answers it
offered, a recommended one marked ★. ← → move between questions.

Typing goes straight into the selected question's answer, and each question
keeps its own draft. ↑ ↓ pick a quick answer; a digit in an empty box picks
one by number.

### The confirm box

Enter does not send. It opens a confirm box that names the question and the
exact answer: `Answer Q2 with: push it`. Enter there sends it; Esc goes back
to your draft. If the window is too small to show the whole answer, the box
says so and Enter sends nothing until you make it bigger.

A sent question leaves the list at once. The answer is recorded, then typed
into the asking tab. When the question is about a push or a pull request, the
board also shows the commits and files that would go out.

Ctrl-A shows the questions already answered, and back. Ctrl-O jumps to the
tab that asked. Because typing goes into the answer, Ctrl-C quits here
instead of `q`.

See [Questions](/docs/guides/questions/) for how questions reach the board
and why each is answered once.

## Memory

The Memory view shows what every brief of this project carries: the
accepted [project context](/docs/guides/memory-and-context/) (and a new draft,
as a diff against it), each memory file with its entries, and the facts
workers proposed.

| Key | Does |
| --- | --- |
| Enter | Accept the selected proposal or context draft. |
| `d` | Delete the selected entry, or reject a proposal or the context draft. `y` confirms; a context draft asks for the reason first. |
| `e` | Open the selected memory file in your editor. |
| `r` | Refresh. |

## Setup

The Setup view is the same form as `kitchn setup`: ↑ ↓ move between fields,
type to edit, ← → choose, Ctrl-S saves and Esc discards.

## The status badge

The board tells Rex how the project is doing, and Rex shows a task icon and
a status badge on the board's pane, so you can see it from another tab. The
board reports one of three states:

| State | When |
| --- | --- |
| Needs you (blocked, with a question) | A task waits under "Needs you", or a sous-chef asked you something. |
| Working | A task is working and nothing waits on you. |
| Idle | Nothing works and nothing waits. |

You come first: a board with a question for you reports "needs you" even
while cooks are working.
