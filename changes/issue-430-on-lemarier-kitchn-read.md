- A planner that ended its turn, with nothing of its own running, holds no
  seat: a queued cook can start. `kitchn status` and the board list it as
  waiting and say what for (its inspection, or the answer to its question);
  `kitchn status --json` gives that as `waiting_for`.
