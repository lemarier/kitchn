- kitchn minds the machine's load. When it is full, new agents wait in a
  queue (`--now` jumps it), cooks' builds slow down, and then cooks pause.
  `kitchn pause` and `kitchn resume` do it by hand.
- The end-to-end tests no longer fail on a machine with few cores, where
  their cooks waited for room.
