- Jobs say how they ended and how far they are: `--done-pattern` and
  `--fail-pattern` read the log's end, `--progress-pattern` shows 9/17 and a
  bar.
- How a job ended is typed once into the tab that started it (`kitchn job:
  your job 21 (just check) ended: exit 0`); a check's end (named or running
  `check`, or `checkCommand`) reaches the sous-chef too.
- `kitchn todo add` puts what only the owner can do (sign in, pay,
  approve) on the board's To-do tab, with a due time; a cook's is proposed
  to its sous-chef. `kitchn todo done <n>` ticks one.
- An inspection a cook asked for reaches its tab even when the cook ended
  its turn instead of running `kitchn wait`: its verdict and result path.
