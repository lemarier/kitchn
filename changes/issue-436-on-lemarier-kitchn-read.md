- `kitchn push <task> --ask` asks the owner to push exactly the branch's
  current head; after "push it", `kitchn push <task>` pushes it once, as the
  project's GitHub account. It never forces, and says so when it cannot tell
  whether a push went out.
- `kitchn land` says it cannot tell, instead of "nothing was pushed", when its
  push was cut short by the time limit.
- `kitchn pr open <task> --title … --body-file …` opens a pull request the same
  way: `--ask` shows the owner its text, target and commits, and one "open it"
  covers the push and the pull request.
- `kitchn comment <number> --body-file …` posts a comment on an issue or pull
  request once the owner approved its text with "post it".
- `kitchn issue new` from the sous-chef now needs the owner's approval of that
  very issue, asked with `--ask`, and works on GitHub only. From the owner's own
  terminal it still creates the issue at once. Cooks and other workers no longer
  create issues.
- `kitchn issue view <number>` and `kitchn pr view <number>` print an issue, or
  a pull request with its review threads, through the project's GitHub account:
  agents need no login to read them. What people wrote is quoted and marked as
  data.
- Sous-chefs and cooks are told to use these commands on GitHub instead of
  their own `gh` and `git push`.
