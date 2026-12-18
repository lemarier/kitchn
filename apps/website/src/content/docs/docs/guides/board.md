---
title: The board
description: The live view above the sous-chef, the Questions tab, and the keys that drive them.
---

The board is a live view of one project: its tasks, the questions waiting for
you, and its sous-chef. `kitchn boot` opens it above the sous-chef in the same
Rex tab; the `boardShare` setting is how much of the tab it takes (80% by
default).

`kitchn board` opens a board for every project; `kitchn board <project>` for
one, by its checkout's folder name, such as `acme-web`. Quitting the board
leaves the agents running.

## Tasks

Each row is an open task and its stage. A cook moves through cooking, inspecting, revise or fixing,
ready, and pull request; a cook waiting on an answer shows that too.

`f` cycles three filters:

| Filter | Shows |
| --- | --- |
| Cooking | Tasks running, or waiting on a question. |
| Needs you | Cooks that finished or failed (decide: pull request, fix, close), and ones that wait on you. |
| All | Everything open. |

Enter opens a task's details: its stage, facts, report, questions, activity
feed and latest screen. There, `o` jumps to its tab, `r` refreshes and `g` asks
the code host about its pull request again. Esc goes back to the list.

## Start a cook from the board

Press `n` and type an issue number, or what to do in words. In a workspace,
start with the repository: `web: fix the footer`. Enter starts it; Esc cancels.

The board starts cooks only on a single project's board, not on the board of
every project.

## Questions

Tab switches between Tasks, Questions and the setup view. The Questions tab
lists each open question as a card: who asked (`cook #42`,
`sous-chef · acme-web`), the question, and the quick answers it offered.

Typing goes straight into the selected question's answer, and each question
keeps its own draft. A digit in an empty box picks a quick answer. Enter once
shows what will be sent; Enter again sends it. The answer is typed into the
asking tab and recorded.

When the sous-chef asks to push or open a pull request, the question names
the action, and the board shows the commits and files that would go out.

You can also answer in the sous-chef's tab instead. It records your answer as
yours, so the board closes the question and the worker that asked gets it.

## Keys

| Key | Does |
| --- | --- |
| `n` | Start a cook: an issue number, or what to do in words. |
| `j` / `k` | Move through tasks. |
| Enter | Open the selected task's details. |
| `o` | Jump to the selected task's tab. |
| `/` | Search; `f` cycles the filter. |
| Tab | Switch between Tasks, Questions and setup. |
| `r` | Refresh. |
| `q` | Quit the board (the agents keep running). |
