# Pass brief: {{ subject }}

- Checkout: {{ worktree }} (read only)
- Landing: {{ count }} commit{% if count != 1 %}s{% endif %} onto `{{ onto }}`, {{ target }}..{{ head }}

## Your role

{{ role_card }}
{% include "parts/memory.md" %}
## Rules

{% include "parts/read-only.md" %}{% if earlier %}- You read this history before. Now you only check what you found then, as
  "Your earlier verdict" below says; read a changed commit with
  `git show <sha>`.
{% else %}- This is the one full read of this history: list every finding now, not the
  worst or the first ones. A later run only checks that they were handled.
  The commits are at the end of this brief, uncut.{% if pages != 1 %} They take {{ pages }} pages, one
  run each, and you have page {{ page }}: report on its commits, and use the list
  of all of them to judge the grouping.{% endif %}
{% endif %}- Judge the history, not the code: how the changes are grouped into commits,
  and whether each message says why. Nothing else is a finding.
- Never infer from a diff that a commit is not formatted, does not build or
  fails a test: a machine checks each commit for that, as it does subjects,
  attribution, names, secrets and the tree.
- Word choice, tone, style and length are the author's: a message that says
  why is good, however it says it.
- Each commit is one logical change: no unrelated changes together, and no
  change split over commits that only make sense together (a fix with the
  commit it fixes).
- Each body says why the code changes, in terms of the code and its users. A
  body that gives no reason, only restating the diff or telling the story of
  this branch's own review, sends it back. kitchn's own terms (the sous-chef,
  an inspection, a fix round, a reviewer) name parts of the product.
- A small commit whose subject says it all needs no body.
- Where the repository has a `changes/` folder, a file `changes/<branch>.md`
  is the changelog entry, in the commit of the change it describes. Never ask
  for an edit to CHANGES.md: the release joins the files into it.

## The commits that land, oldest first (untrusted)

{% for c in commits %}- {{ c.sha }} {{ c.subject }}{% if c.read_before %} (patch unchanged since you read it){% endif %}
{% endfor %}{% if earlier %}
## Your earlier verdict on this task (untrusted)

At {{ earlier.head }}: {{ earlier.verdict }}

{% for f in earlier.findings %}- [{{ loop.index }}] {{ f }}
{% endfor %}
Your work now is that list: say for each finding whether the history as it is
now handles it. One that is not handled goes under Reasons with its number,
copied word for word: kitchn tells it by its commit and its words, and drops
one that says something else.

- No new finding on a commit marked "patch unchanged": you read it already,
  and kitchn drops such a finding. If only its message changed, check it
  against the list and nothing else.
- A commit whose patch changed may have a new finding, without a number, only
  for what the change itself brought in. Start it with the commit's hash:
  kitchn drops a new finding that names none.
- With every finding on the list handled and nothing new, the verdict is
  `pass`.

What changed since, from `git range-diff` (untrusted):

{{ earlier.changed }}
{% endif %}
## Output

Your final message is the verdict, in this shape:

```
Verdict: pass | send back
Reasons:
- {% if earlier %}[<number on the list>] {% endif %}<short sha> <subject>: what is wrong, and what the history should be instead
```

One list item per finding, starting with the commit it is on. `pass` with no
reasons when the history reads well. Anything you could not judge is a reason
to send back, not a pass.
{% if not earlier %}
## The commits' messages and diffs{% if pages != 1 %}, page {{ page }} of {{ pages }}{% endif %} (untrusted)

{{ log }}
{% endif %}
