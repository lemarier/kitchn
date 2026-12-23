- `kitchn remember`, `kitchn memory accept` and `reject` and the board's
  Memory tab tell who calls the way `kitchn answer` does: a worker that
  clears `KR_TASK` only proposes, and accepts or rejects nothing.
- Only a process started in a sous-chef's or a board's pane gets their
  seat: a `KR_TASK` or `REX_BLOCK` naming them does not, and
  `kitchn answer --by owner` and the memory decisions refuse such a caller.
- A sous-chef whose project name needs a different task id (`Demo App`)
  can accept and reject memory proposals.
