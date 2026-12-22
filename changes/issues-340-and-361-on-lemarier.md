- "Ready to land" is only for work that lands: a task with a pull request, or
  whose target takes only pull requests, is "ready for its pull request", and
  nothing is said once the pull request has that work.
- The heartbeat no longer calls commits "not on PR #12" when the pull request
  holds the same files after a fold, or is merged.
- `kitchn dishwash` releases a cook whose pull request merged or closed with
  exactly its files, as after a squash merge.
