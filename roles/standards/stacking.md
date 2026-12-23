# Stacking

A stack is a chain of branches on the default branch, one PR per branch, each PR
based on the branch below it, so a reviewer sees one layer at a time. Stack only
when a change builds on another unmerged change; consider it when it changes the
same files as another cook's open PR (whichever merges second may conflict).
Shared files never hold back a PR on the default branch, and independent work
starts from there. A stack is a line: a branch has one PR on top of it at most,
so new work goes on the top of the stack.

## For a cook on a stacked branch

Your branch starts from the lower layer's branch, so its commits are below yours.
Change only what your issue needs. If the lower layer needs a fix, stop and say
so in your report: a lower layer's concern is never committed on a higher branch.

## For the sous-chef shipping a stack

kitchn's cooks work in separate worktrees, so link stacks through the API rather
than local stack state:

1. Push the lower branch first if it is not on the remote yet.
2. Open the upper PR with `--base <lower branch>`.
3. Link them, every PR from the lowest up: `gh stack link <lower> <upper>`, or
   `gh stack link <stack-number> <new-branch>` to add to an existing stack.
4. Read the stack back with `gh stack view --json`.

Every one of these has remote effects and needs the owner's approval.

## Non-interactive use

`gh stack` opens prompts or a full-screen view when it sees a terminal, which
hangs an agent. Always:

| Run | Never run bare |
| --- | --- |
| `gh stack view --json` | `gh stack view` |
| `gh stack submit --auto` | `gh stack submit` |
| `gh stack init <branch>...` | `gh stack init` |
| `gh stack add <branch>` | `gh stack add` |
| `gh stack checkout <target>` | `gh stack checkout`, `gh stack switch`, `gh stack modify` |

With more than one remote, pass `--remote <name>` to `push`, `submit`, `sync`,
`rebase` and `link`, or set `git config remote.pushDefault` locally. `sync`
pushes as well as rebases, and `link` can push and change PR bases: neither is a
read-only check.

## Keeping it current

When a lower layer gets a new head, the layers above must be rebased onto it
(`gh stack rebase --upstack` in a local stack, or a rebase onto the new lower
head) and pushed with a lease. A review verdict for an upper layer still holds
when its own patch is unchanged (`git patch-id` matches); otherwise review again.

When a lower PR merges, restack the one above it. In its worktree, with no local
stack yet:

1. `gh stack checkout <upper PR>` takes the stack from GitHub.
2. `gh stack rebase` moves the branch onto what the lower PR merged into, without
   the merged commits, squashed or not.
3. `gh stack push` force-pushes it, with a lease. Get the owner's yes first,
   always for a PR they reviewed. `gh stack sync` does both steps at once, so
   run it only with that yes.

Merging is the owner's, with `gh stack merge <target> --yes`; `gh pr merge`
cannot merge a stack.
