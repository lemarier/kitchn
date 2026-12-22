{% if members is defined and members %}## This workspace

A workspace of {{ members | length }} repositories in {{ root }}, run as one project. Each task works in one of them: `{{ kitchn }} cook -C {{ root }} --repo <name> "<task>"` (or "<name>: <task>"). Read across them freely; a worker writes in its own repository only.
{% for m in members %}- {{ m }}
{% endfor %}
{% else %}## This repository

{% endif %}{% if host == "github" %}Hosted on GitHub{% if not members is defined or not members %} ({{ slug }}){% endif %}: issues, pull requests and CI through `gh`.
{% elif host == "gitlab" %}Hosted on GitLab{% if not members is defined or not members %} ({{ slug }}){% endif %}: issues, merge requests and pipelines through `glab` (`glab mr view`, `glab ci trace <job>`; `glab mr create` only once {{ owner }} approves). Say merge request (MR), not pull request.
{% elif host == "azure" %}Hosted on Azure DevOps{% if not members is defined or not members %} ({{ slug }}){% endif %}: work items, pull requests and pipelines through `az` (`az repos pr show --id <n>`, `az boards work-item show --id <n>`, `az pipelines runs show --id <n>`; `az repos pr create` only once {{ owner }} approves). Work items stand for issues.
{% else %}No code host: git only. There are no issues, pull or merge requests, or CI. Work comes from {{ owner }}'s written tasks, and a push sends only the branch, once {{ owner }} approves.
{% endif %}{% if skills %}Use these skills for this {% if members is defined and members %}workspace{% else %}repository{% endif %}'s work: {% for s in skills %}`{{ s }}`{% if not loop.last %}, {% endif %}{% endfor %}.
{% endif %}
