- On GitHub, a cook whose issue or task names a file that an open pull request
  changes starts on that pull request's branch; its brief and the board say
  "stacked on #N". `--base` keeps it off.
- `kitchn rebase` compares what a cook changed the same way, and moves an
  unpushed branch onto the pull request that changes the same files.
- `kitchn ready` says how to open a stacked cook's pull request with
  `gh stack link`; `kitchn land` refuses one without `--onto`.
