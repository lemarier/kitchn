- `kitchn land` takes several tasks, or `--ready --onto <branch>` for all that
  are reviewed, and lands them with one check and one push. One that conflicts
  or breaks the checks is left out and named; the rest land.
- `kitchn land` checks every commit (`commitCheckCommand`; format and build in
  Rust) before the pass and names the one that fails. Cooks run it with
  `kitchn land <task> --commits`.
- A rebase that ran out of time or could not sign is no longer reported to the
  cook as a conflict.
- `kitchn land` stops after `landMinutes` (120), pushing nothing; failed
  checks show the end of their output, the rest is in a log.
