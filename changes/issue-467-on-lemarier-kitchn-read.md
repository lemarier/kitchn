- `kitchn tidy` also keeps a tab whose questions, run log or last turn cannot
  be read, and says why. A line that cannot be read keeps it until that file
  is quiet for ten minutes.
- By the same rule, a cook whose questions or run log cannot be read is not
  paused for load, nor called idle by the heartbeat. One whose feed cannot be
  read is not asked for a status.
