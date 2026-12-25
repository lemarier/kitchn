- `kitchn cancel <queued-id>` drops a command that waits for room and says
  which; one already started is refused.
- In a full house, `kitchn fix` gives the round to its cook when that is done
  and idle at its prompt, instead of queueing a fresh agent. While a cook is
  paused, being paused or was just paused for load, the fix waits instead.
