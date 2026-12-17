## This repository

{% if host == "github" %}Hosted on GitHub ({{ slug }}): issues, pull requests and CI through `gh`.
{% elif host == "gitlab" %}Hosted on GitLab ({{ slug }}): issues, merge requests and pipelines through `glab` (`glab mr view`, `glab ci trace <job>`; `glab mr create` only once {{ owner }} approves). Say merge request (MR), not pull request.
{% elif host == "azure" %}Hosted on Azure DevOps ({{ slug }}): work items, pull requests and pipelines through `az` (`az repos pr show --id <n>`, `az boards work-item show --id <n>`, `az pipelines runs show --id <n>`; `az repos pr create` only once {{ owner }} approves). Work items stand for issues.
{% else %}No code host: git only. There are no issues, pull or merge requests, or CI. Work comes from {{ owner }}'s written tasks, and a push sends only the branch, once {{ owner }} approves.
{% endif %}{% if skills %}Use these skills for this repository's work: {% for s in skills %}`{{ s }}`{% if not loop.last %}, {% endif %}{% endfor %}.
{% endif %}
