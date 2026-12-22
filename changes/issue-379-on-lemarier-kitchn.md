- On GitHub, a cook whose issue or task names a file that an open pull request
  changes starts on that pull request's branch; its brief and the board say
  "stacked on #N". `--base` keeps it off.
- `kitchn rebase` compares what a cook changed the same way, and moves an
  unpushed branch onto the pull request that changes the same files.
- `kitchn ready` says how to open a stacked cook's pull request with
  `gh stack link`; `kitchn land` refuses one without `--onto`.
- When the pull request under a stacked cook merges, the sous-chef is told once
  to restack the cook; `kitchn rebase` moves a branch that was never pushed.
- A cook that shares files with a pull request it is not stacked on is said to
  the sous-chef, and `kitchn ready` compares once more before it suggests a
  pull request.
