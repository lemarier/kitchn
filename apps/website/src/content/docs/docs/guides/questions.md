---
title: Questions
description: How agents ask with kitchn ask, how you answer on the board or with kitchn answer, why each question is answered once, and the guard that sends a stray question back or brings it to the sous-chef.
---

Nobody watches a cook's terminal, so an agent never asks a question there
and never guesses. It asks through kitchn, then stops, and the answer is
typed into the tab that asked.

## Who asks whom

| Asker | Asks | Answered by |
| --- | --- | --- |
| A cook | The sous-chef | The sous-chef, when its authority and its journal cover it. Otherwise it leaves the question for you. |
| The sous-chef | You, on the board's Questions view | You. |
| A gardener or an issue drafter | You, on the board, through kitchn | Only you. |

The sous-chef's tab is where a cook's question arrives, as a line that
starts `kitchn question from cook #42 (acme-i42), Q1: …`. The same question is
on the board's Questions view, marked `→ sous`. You can answer it there
yourself. The question a sous-chef asks you is marked `→ you`, and only those
count under Needs you and in the board's status badge. See
[The board](/docs/guides/board/#questions).

A question is one short line, its background apart, and up to nine short,
labelled options:

```sh
kitchn ask "Fix the footer links here or file an issue?" \
  --why "The footer links 404 on staging since the docs moved." \
  --option "fix here: point them at the new docs in this branch" \
  --option "file an issue: leave the footer as it is for now" \
  --recommend 1 --action decision
```

- `--why` holds the background. The board shows it dimmed under the
  question; on a phone, two lines and "more".
- `--option` adds a quick answer; the board offers each one under a single
  key. Its label comes first; after the first `: `, what it does, shown
  dimmed beside it. Picking it answers with the label. An option is one line
  of at most 120 characters: keep the detail in `--why`. `--recommend` marks
  the one the asker suggests, counting from 1; the board shows it with a star.
- `--action` says what a yes would do: `push`, `pr`, `restart`, `cleanup` or
  `decision`. For `push` and `pr`, the board shows the commits and files that
  would go out.
- `--about <task>` is for a sous-chef asking you about one of its cooks.
- `--task` names the asking task; inside a worker's tab it is taken from the
  environment.

Without `--option`, the board reads quick answers out of the question's text:
lettered options such as `(a) … (b) …`, the words in its last parenthesis, or,
for a question that opens with a verb such as `push` or `should` and ends in
a question mark, "yes" and "not yet". Pass `--option` to be exact.

After asking, `kitchn ask` prints who was asked, for example
`asked the sous-chef as Q1`, and the agent stops and waits. An unanswered
question is not consent: nothing that needed the answer goes ahead.

## Answering on the board

On the board, select the question, pick a quick answer or type your own, and
confirm it in the [confirm box](/docs/guides/board/#the-confirm-box). Enter
opens the box and a second Enter sends. A click or tap only selects. The
board then runs `kitchn answer --by owner` for you.

The question leaves the list at once. The status line says `sent: answered Q2
…` when the answer was recorded and typed, or `not sent: …` and the question
comes back when it was not.

## Answering from a terminal or the sous-chef's tab

You can answer from your own terminal:

```sh
kitchn answer --by owner acme-i42 "fix here"
```

| Flag | Does |
| --- | --- |
| `--by sous-chef` | The default. The sous-chef answers a worker within its authority. |
| `--by owner` | You answer. It is refused from a worker: kitchn reads who is calling from the processes and the tab it runs in, not from the flag, and refuses when Rex cannot say or a task's record cannot be read. The sous-chef is told what you answered, so its journal keeps up. |
| `--relayed` | You said the answer in the sous-chef's tab, and the sous-chef records it. Only the sous-chef of that project may do this. The answer is kept as yours and is not sent back to the sous-chef. A review is never posted this way. |
| `--q <n>` | Answer only question `n`. Without it, `kitchn answer` answers all of the task's open questions. With `--relayed` it answers the one open question and is refused when several are open. |

kitchn notes how each answer given as yours came in (the board, a command or
the sous-chef), and from which pane, in `answers.jsonl` beside the asker's
questions, refused ones included.

So when you answer a board question by talking to the sous-chef, it records
your words with `kitchn answer --relayed`, and the board drops the question
too.

## What the asking agent gets

The answer is typed into the asking tab as one line:
`Answer from Dana (Q1): fix here`. For a question the sous-chef asked you, it
arrives in the sous-chef's tab the same way. When the asker's tab is closed,
`kitchn answer` refuses and says so: `kitchn reopen <task>`, or
`kitchn souschef` for a sous-chef, then answer again.

Only an agent that kitchn has identified in the sous-chef's pane gets a typed
answer, because a restored shell would run it as a command. An answer is also
never typed into a turn, a dialog or text you have not sent. Until the pane is
identified and shows an empty prompt, the answer is kept, and `kitchn answer`
prints why, such as `waiting to deliver: the pane shows a dialog`. kitchn types
it as soon as the agent's turn ends. The board counts such answers beside
ANSWERED, and `ctrl-a` lists each one with its reason until it is typed.

Some answers kitchn acts on itself: posting a review, starting a second read,
releasing disk space, fast-forwarding a checkout. The sous-chef that asked is
told of your answer too, and whether kitchn could finish it.

## Each question is answered once

An answer is recorded before it is typed, and a question that already has an
answer refuses a second one: `kitchn answer` fails and types nothing. So when
you answer on the board while the sous-chef answers the same question, only
the first answer counts. An answer is for one question: without `--q <n>`,
`kitchn answer` takes the task's one open question, and when several are
open it refuses, lists them and asks for `--q`. It says which question it
recorded before typing the answer.

Recording is once; typing is retried until it is delivered. If the asking tab
can't take the answer yet, say because typing into it failed, kitchn says the
question was not delivered and the same `kitchn answer` delivers it on the
next try. If kitchn stops after the line reached the tab but before it noted
the delivery, a retry can type the same answer a second time. It is the same
answer, never a different one.

Lines kitchn types into a sous-chef itself (update notes, a stale context,
a memory proposal, a message) are queued under a key and retried the same way
until delivered, when the sous-chef's tab is open and ready. One that no
longer matters is dropped.

## Questions kitchn asks itself

kitchn asks you some questions in the sous-chef's name. They go on the board
as questions to you, and you answer them like any other.

- A gardener or an issue drafter lists exactly what it would create and asks
  for your approval, with the options "do all of it" and "none of it". Only
  you answer it, naming its number; the sous-chef's own answer is refused.
  They create issues only after "do all of it", once. A free-text answer is
  never an approval: the gardener revises and asks again.
- A task that is stuck asks whether to recover it, park it or close it.
- kitchn offers finished cooks for release and asks which ones to let go
  (see [Tidy and dishwash](/docs/guides/tidy-and-dishwash/)).
- A sous-chef that keeps closing asks whether to reopen it or turn it off.

For these, `kitchn answer` needs `--q <n>`. Free text without a number never
settles them.

## The ask guard

Agents sometimes end a turn with a question in their own terminal anyway. When
the sous-chef, a cook, a gardener or an issue drafter does that without a
`kitchn ask` during the turn, its stop hook sends it back once:

- a cook, gardener or issue drafter is told to ask with `kitchn ask`, then
  carry on or wait;
- the sous-chef is told to put the question on the board with `kitchn ask`.

It sends the agent back once per turn, never in a loop. The one-shot
expediter, commis and inspector can't be answered mid-run (their briefs say
to put open decisions in their output), so the guard leaves them alone.

An agent's own question dialog (Claude's choice dialog, a Codex prompt)
waits in the middle of a turn, where nobody sees it. For a cook, gardener or
issue drafter, the guard refuses Claude's dialog before it opens and points
the agent to `kitchn ask`; the sous-chef and your own sessions keep theirs.
A dialog that opens anyway is read from the worker's tab and filed as its
question to the sous-chef, once, with its options. The sous-chef answers it
with `kitchn answer`: by the option's number or name, then any order after
a `:`, typed once the dialog has closed. A dialog that is gone or has
changed is refused, and nothing is typed.

A permission prompt (may the agent run this command?) is yours to answer,
as an approval is, and kitchn offers only its one-time yes and no: it never
chooses "don't ask again" or any other lasting grant.

Turn it off with `"askGuard": false` in your
[settings](/docs/reference/settings/).

## Orders and messages

Orders go the other way. `kitchn tell <task> "<text>"` types a line into a
worker's tab, signed "Order from the sous-chef", and records it in the
worker's activity feed. It refuses when the worker has no tab, its tab is
closed, or it is a headless run (a review, research or an inspection), which
reads nothing typed into its tab.

`kitchn souschef tell "<text>"` sends the project's sous-chef a message,
reopening it first if it was closed, and says whether it was delivered or
queued, with the message's id. `kitchn souschef messages` lists what the
sous-chef sent and received: each is queued, delivered or read, and any
reply. A message counts as read once the receiving agent starts its next
turn. `kitchn souschef reply <id> "<text>"` answers a message you received,
back to its sender. A message holds at most 2000 bytes.
