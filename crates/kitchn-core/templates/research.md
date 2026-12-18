# Research brief: {{ slug }}

- Checkout: {{ worktree }} (detached at {{ base_sha }}; read only)

## Your role

{{ role_card }}
{% include "parts/standards.md" %}{% include "parts/memory.md" %}
## Rules

{% include "parts/read-only.md" %}- Answer the question for this repository. Stay on it; note neighbouring
  problems briefly under Uncertainty.
- Another agent may research the same question on its own. Do not try to
  guess or match its answer.

## Output

Your final message is the research note. Use this shape:

```
Question: <the question>
Answer: <two or three sentences>
Findings:
1. <claim>. Evidence: <path:line | URL>
Options: <approaches with their trade-offs, when there is more than one>
Open questions: <decisions only the owner can make>
Uncertainty: <what you could not verify>
```

## Question

{{ question }}
