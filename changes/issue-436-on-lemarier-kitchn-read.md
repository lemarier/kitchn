- `kitchn push <task> --ask` asks the owner to push exactly the branch's
  current head; after "push it", `kitchn push <task>` pushes it once, as the
  project's GitHub account. It never forces, and says so when it cannot tell
  whether a push went out.
- `kitchn land` says it cannot tell, instead of "nothing was pushed", when its
  push was cut short by the time limit.
