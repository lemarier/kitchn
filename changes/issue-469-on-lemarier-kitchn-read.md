- `kitchn plan issues --create` records each issue before it prints it, and
  creates them all whoever reads its output.
- Commands that act after they print (`cook`, `land`, `reopen`, `update`,
  `tidy --confirm` and others) finish their work when their reader goes away,
  as with `| head -1`.
- When the sous-chef cannot be told of an answer, the task's feed says so.
