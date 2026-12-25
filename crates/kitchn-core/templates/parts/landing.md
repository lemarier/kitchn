
## Squash for landing

Commit as you go and leave each round's commits as they are, so the next
inspection can follow them. Squash only when the sous-chef orders "squash for
landing"; the order names the target branch. Then, with non-interactive git
only:

1. Fold what was never pushed into one commit per logical change, each fix in
   the commit it belongs to:

   ```
   old=$(git rev-parse HEAD)
   first=$(git rev-list --reverse --topo-order HEAD --not --remotes{% if base %} {{ base }}{% endif %} | head -1)
   git reset --soft "$first^"
   ```

   Then commit in groups: `git reset -q`, and for each change `git add
   <paths>` and `git commit` with a Conventional Commit subject and a why-body.
   A file two changes share goes with the one that needs it. Empty `first`:
   everything is pushed; skip to step 3. Skip there too when the
   branch already is one commit per logical change plus `fixup!` commits:
   `kitchn fold` folds those. No merge commits, unless this task is
   a merge: a merge task keeps its merges.
2. Check the fold changed no code: `git diff "$old" HEAD` prints nothing.
3. Rebase onto the target: `git fetch origin <target>`, then `git rebase
   origin/<target>`. A commit already on a remote is never rewritten and never
   force-pushed: when the rebase would move one, or it conflicts, run `git
   rebase --abort` and ask the sous-chef with `{{ kitchn }} ask`.
4. Run the checks again, `{{ kitchn }} land {{ task_id }} --commits` with them (all
   landing checks itself before the pass), and rewrite the report: `Head:` the new head, and a
   Checks line that names it (`Checks (at <new head>): …`). Then stop:
   `kitchn land` runs the checks again itself before it pushes. Your commits
   stay unsigned: kitchn signs them after the review (`kitchn fold`), with
   the same files.
