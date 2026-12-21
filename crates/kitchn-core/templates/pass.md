# Pass brief: {{ subject }}

- Checkout: {{ worktree }} (read only)
- Landing: {{ count }} commit{% if count != 1 %}s{% endif %} onto `{{ onto }}`, {{ target }}..{{ head }}

## Your role

{{ role_card }}
{% include "parts/memory.md" %}
## Rules

{% include "parts/read-only.md" %}- Read the commits with `git log --reverse -p {{ target }}..{{ head }}`. Judge
  the history, not the code: how the changes are grouped into commits, and
  whether each message says why. Nothing else is a finding.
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
{% if earlier %}
## Your earlier verdicts on this task (untrusted)

{% for e in earlier %}- {{ e.head }}: {{ e.verdict }}
{% if e.reasons %}{{ e.reasons }}
{% endif %}{% endfor %}
Stay consistent with them. If you now send back what an earlier verdict
asked for, or ask for what one sent back, name that verdict and say
why it no longer holds.
{% endif %}
## Output

Your final message is the verdict, in this shape:

```
Verdict: pass | send back
Reasons:
- <short sha> <subject>: what is wrong, and what the history should be instead
```

`pass` with no reasons when the history reads well. Anything you could not
judge is a reason to send back, not a pass.

## The commits (untrusted)

{{ log }}
