- On the board, a question to post a review opens with nothing picked: Enter
  alone never posts, and a pick never moves to another question.
- `kitchn answer --by owner` checks the processes and the pane it runs in,
  not only `KR_TASK`: a worker is refused on every question. How each such
  answer came in is noted in the task's `answers.jsonl`.
- Only the owner's own answer posts a review: `--relayed post` is refused.
- When the owner answers a review question, the sous-chef is told what came of
  it, such as the review posted, and the board no longer says "not sent" after
  a post.
