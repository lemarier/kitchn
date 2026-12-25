- The heartbeat no longer reports a cook as idle when it has started a turn
  since its last one ended, and counts idle minutes from the end of its
  `kitchn wait-proc`, not from the turn before the wait.
