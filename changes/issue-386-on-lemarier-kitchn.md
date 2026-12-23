- Sharing files with an open pull request is advice: `kitchn ready` and
  `kitchn rebase` say "overlaps #N; consider stacking", and nothing waits.
  `kitchn rebase --stack` puts an unpushed cook on top of it.
- Lockfiles, `changes/` notes, pull requests idle for 14 days and those no
  cook of the project made don't count as overlap, at cook start either.
