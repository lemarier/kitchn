---
title: Questions
description: How agents ask with kitchn ask, how answers go back once, and the guard that sends a stray question back or brings it to the sous-chef.
---

Nobody watches a cook's terminal, so an agent never asks a question there
and never guesses. It asks through kitchn, and the answer comes back to the
tab that asked.

## Who asks whom

| Asker | Asks | Answered by |
| --- | --- | --- |
| A cook | The sous-chef | The sous-chef, when its authority and journal cover it. Otherwise it asks you. |
| The sous-chef | You, on the board's Questions view | You. |

A question is one short line, its background apart, and a few labelled
options:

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
  dimmed beside it. Picking it answers with the label. `--recommend` marks
  the one the asker suggests.
- `--action` says what a yes would do: `push`, `pr`, `restart`, `cleanup` or
  `decision`. For `push` and `pr`, the board shows the commits and files that
  would go out.
- `--about <task>` is for a sous-chef asking you about one of its cooks.

After asking, the agent stops and waits. An unanswered question is not
consent: nothing that needed the answer goes ahead.

## Answering

On the board, select the question, pick a quick answer or type your own, and
confirm it in the [confirm box](/docs/guides/board/#the-confirm-box). Or tell
the sous-chef in its tab: it records your words as your answer with
`kitchn answer --relayed`, so the board drops the question too.

The sous-chef answers its cooks with `kitchn answer <task> "<text>"`. Either
way, the answer is recorded first, then typed into the asking tab.

## Each question is answered once

An answer is recorded before it is typed, and a question that already has an
answer refuses a second one: `kitchn answer` fails and types nothing. So when
you answer on the board while the sous-chef answers the same question, only
the first answer counts. An answer is for one question: without `--q <n>`,
`kitchn answer` takes the task's one open question, and when several are
open it refuses, lists them and asks for `--q`. It says which question it
recorded before typing the answer.

Recording is once; typing is retried until it is delivered. If the asking tab
can't take the answer yet, kitchn tries again later. If kitchn stops after
the line reached the tab but before it noted the delivery, a retry can type
the same answer a second time. It is the same answer, never a different one.

Lines kitchn types into a sous-chef itself (update notes, a stale context,
a memory proposal) are queued under a key and retried the same way until
delivered, when the sous-chef's tab is open and ready. One that no longer
matters is dropped.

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

The gardener and the issue drafter ask for your approval on the board too:
kitchn writes the question, listing exactly what will be posted, with the
options "do all of it" and "none of it". Only you answer it, by its number;
they create issues only after "do all of it", once.

Turn it off with `"askGuard": false` in your
[settings](/docs/reference/settings/).

## Orders

Orders go the other way. `kitchn tell <task> "<text>"` types a line into a
worker's tab, signed, and records it in the worker's activity feed.
`kitchn souschef tell "<text>"` sends the project's sous-chef a message,
reopening it first if it was closed, and says whether it was delivered.
