- `kitchn tell` says "told" only once the agent started a turn. When the pane
  shows a dialog or unsent text, it says "queued: …" and types the order once
  the prompt is empty; answers, inspections and messages wait the same way.
- `kitchn reopen` answers Claude's resume question with the full session, and
  returns once the prompt is empty.
- Agents start without their update check, so no update menu covers a cook's
  prompt.
