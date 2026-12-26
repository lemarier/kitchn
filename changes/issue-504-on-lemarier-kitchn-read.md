- Answers, orders and new workers no longer wait for a whole
  `kitchn dishwash --confirm`: they go out between two tasks. The same for
  `--empty` and `--trim`, between two entries. A task that is reopened,
  protected or used again while the cleanup runs is kept.
- When an answer sent from the board waits more than a few seconds, the
  status line says what for, as "Q3 waits for another kitchn command to
  finish, such as a cleanup".
