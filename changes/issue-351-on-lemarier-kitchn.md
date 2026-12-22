- On GitHub, kitchn reads every pull request's checks, reviews and
  mergeability in one query a project every five minutes, and the
  heartbeat, the board and the review desk share the answer. `g` on the
  board reads it again when it is over a minute old.
- When GitHub refuses a call for its rate, every kitchn command stops
  calling as that account until GitHub takes calls again; the board's header
  says "GitHub paused" and its System view why and for how long.
- `kitchn ci` shows the default branch's checks, `kitchn ci <pr>` a pull
  request's, and `kitchn ci --wait <pr>` waits for them, all from the shared
  copy. GitHub only.
- Sous-chef and cook briefs follow checks with `kitchn ci`, no longer with
  `gh run watch`.
- Tasks that land together no longer fail now and then with git's "failed to
  read … commondir": kitchn adds and removes a repository's worktrees one at
  a time.
