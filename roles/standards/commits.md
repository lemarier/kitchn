# Commits and pull requests

## Commits (cooks)

- Commit only on your own branch, in your own worktree. Author and committer are
  the clone's configured identity: never pass `--author` or change `user.name`,
  `user.email` or signing settings. A cook's commits are unsigned;
  `kitchn fold` signs them, outside its tab.
- Read `git status` and the full diff first. One purpose per commit; stage only
  the intended files or hunks; leave unrelated work alone.
- A changelog entry goes in the commit of the change it describes. Where the
  repository has a `changes/` folder, write it as `changes/<branch>.md` (the
  branch's last path part) and leave `CHANGES.md` to the release.
- Run the relevant checks and read the staged diff before committing. Each commit
  should build and pass.
- Message: match the repository's style (`git log --oneline -20`). Without one,
  use a conventional prefix (`fix:`, `feat:`, `docs:`, `test:`, `refactor:`,
  `chore:`, `perf:`, `build:`, `ci:`) and a short imperative subject, about 50
  characters and never over 72, no trailing period. Add a body only for a reason
  or constraint the diff cannot show.
- No AI attribution of any kind ([writing.md](writing.md)). No Signed-off-by
  unless the repository requires it and the owner adds it.
- Never amend, rebase or rewrite published history unless the task says so.

## Pushing and pull requests (sous-chef, with the owner's approval)

- On GitHub, a cook's branch goes out with `kitchn push <task>` and its pull
  request with `kitchn pr open <task> --title "<title>" --body-file <file>`:
  `--ask` first, then the same command once the owner approved. Both check the points below that a program can check, and
  never force. On another code host, use its own tools (`git push`, `glab`,
  `az`), each with the owner's yes. Push by hand only what they refuse by name, with the owner's yes.
- In a project that signs, run `kitchn fold <task>` first: nothing unsigned is
  pushed.
- Before pushing, check the commits ahead of the base and their full messages,
  the diff, the remote and the branch name. Push an explicit ref. A rebase that
  needs a force push uses `--force-with-lease` against the head you saw; never
  force-push the default branch.
- After pushing, confirm the remote head is the commit that was checked. A local
  pass says nothing about an older remote head.
- One result per PR. Title: the commit rules above (squash merges use it), or
  `type(scope): subject` naming the real symbol the change is about.
- Body: a briefing under 40 lines, with these sections in order and empty ones
  dropped: **Why**, **What changed**, **Scope** (what is deliberately not in it),
  **Tradeoffs** (alternatives rejected, and why), **Blast radius** (who and what
  it can affect), **Verification** (commands run and their results, the live
  check, and what is still unverified). Link the issue with "Closes #N".
- Pass the body through a file (`--body-file`) and read the published PR back:
  title, body, base branch, and no attribution text added by a tool.
- Open PRs ready for review unless the owner wants a draft. Never merge.
