- A headless Claude run's usage counts the tokens its subagents spent.
- The board's task detail shows the subagents a task's agent has at work;
  their commands are logged under their own id.
- Each station caps its agent's own subagents, 3 at once by default
  (`subagentCap`).
- `headlessBudgetUsd` caps what a headless Claude run may spend; unset,
  nothing is capped.
- Cooks, inspectors and sous-chefs are told to hand reading, never edits,
  builds or tests, to their agent's own subagents.
