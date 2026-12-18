# Context brief: {{ slug }}

- Checkout: {{ worktree }} ({{ branch }}, detached at {{ base_sha }}; read only)

## Your role

{{ role_card }}
{% include "parts/standards.md" %}{% include "parts/memory.md" %}
## Rules

{% include "parts/read-only.md" %}- Read this checkout only: it is {{ branch }} at {{ base_sha }}. Do not read
  other branches, worktrees or pull requests.
- Read CLAUDE.md, AGENTS.md and README first, with the files they point to.
  Agents load those files themselves: add only what they do not already say,
  and never copy them.

## Task

Write the project overview kitchn puts into every brief for this repository,
ahead of the project memory. Keep it between 2 and 3 KB of Markdown: under
1 KB is refused as too short, and over {{ cap }} bytes as too long. Cover, in
this order and only where the repository's own instruction files leave a gap:

1. What the project is, in two or three sentences.
2. Its parts and services, and where each lives (paths).
3. How to build, test and run it: the exact commands.
4. Conventions a newcomer would break: naming, errors, tests, commits.
5. Where things live that are hard to find.

State facts you checked in this checkout, with paths. Leave out what you could
not verify, history, plans and anything that changes every week. When an
accepted context is above, keep what still holds and correct what changed:
the owner reviews your draft as a diff against it.

## Output

Your final message is the overview itself, nothing before or after it: no
greeting, no notes about your work, no code fence around it.
