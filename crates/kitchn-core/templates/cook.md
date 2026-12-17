# Cook brief: {{ slug }} #{{ issue }}

- Worktree: {{ worktree }}
- Branch: {{ branch }} (from {{ base }} at {{ base_sha }})
- Report: {{ worktree }}/{{ report_name }}

{% if stack %}## Stack

This issue builds on #{{ stack.issue }}, which is not merged yet. Your branch starts from
{{ stack.branch }}, so its commits are already below yours. It will ship as a stacked pull
request (gh stack) on top of that branch. Change only what this issue needs. If
the lower layer needs a change, stop and say so; do not fix it on your branch.

{% endif %}## Your role

{{ role_card }}
{% include "parts/standards.md" %}
## Authority

- You may edit files in your worktree and commit on your branch.
- You may not push, open or comment on pull requests, change issues, merge,
  delete branches, or touch other worktrees. The sous-chef does those after the
  owner approves.
- Stay within the issue's scope. If the issue is unclear or needs a product
  decision, stop and ask in this terminal instead of guessing.
- Run the repository's checks before you report.

## Commits

{% include "parts/commits.md" %}{% include "parts/cook-finish.md" %}
## Issue

{{ issue_title }}
{{ issue_url }}

{{ issue_body }}
