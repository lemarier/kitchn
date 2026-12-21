---
title: Adopt a pull request
description: Tie a pull request that already exists to a cook with kitchn attach, how the heartbeat finds others itself, and the options for starting a cook from existing work.
---

kitchn watches the pull request of each cook: its checks, and whether they
failed. Usually it learns the number by itself. `kitchn attach` is for when
it did not, or found another one.

## Attach a pull request to a cook

```sh
kitchn attach acme-web-fix-the-login-redirect 42
```

```
acme-web-fix-the-login-redirect: PR #42 attached; the next heartbeat reads it
```

The first argument is the cook's task id (`kitchn status` lists them). The
second is the pull request number on the project's code host. The task must
exist. kitchn does not ask the code host whether the pull request exists
when you attach it.

What it does:

- Records the number on the task and adds `PR #42 attached` to its activity.
- Forgets what it knew about the cook's checks, so the next heartbeat reads
  pull request 42 afresh.

From then on, the heartbeat asks the code host for the pull request's
checks. Settled checks on a commit are not asked again, and merged or
closed pull requests never are. When checks fail on a head, it tells the
project's sous-chef once for that head, with the failed check names and
links. The sous-chef then has the cook fix it. The board shows the pull
request on the task. It works with GitHub, GitLab and Azure DevOps; see
[Code hosts](/docs/guides/code-hosts/).

Attaching a new number replaces the old one.

## When you do not need it

The heartbeat also looks, for each open cook with no pull request, for one
opened from the cook's pushed branch. This covers the common case where the
sous-chef or you pushed and opened it. When it finds one, it records it and
adds `PR #n found for its branch` to the activity. It looks only at pushed
branches, and only again when the branch moved or after a while. It never
replaces a number you attached.

Attach when the pull request comes from a different branch than the cook's,
when the cook's branch was renamed, or when you want it watched now.

## Start a cook from work that exists

`kitchn attach` ties a pull request to a cook that already exists. It does
not create a cook. To bring other work in, start a cook on top of it:

```sh
kitchn cook "finish the redirect fix" --base origin/dana/login-redirect
```

`--base <branch>` starts the cook's new branch from that branch instead of
the default branch or a stack. Without it, a cook for an issue stacks on the
one open dependency's branch, and refuses to start when a dependency has
no branch yet or several are open: it asks you to pass `--base`.

`--from <file>` reads the task from a file instead of the command line. Use
it when the description is long, such as notes from an earlier session:

```sh
kitchn cook --from notes/login-redirect.md --base origin/dana/login-redirect
```

The cook gets its own worktree and branch, and its brief holds the task as
written. Once it pushes and a pull request exists, the heartbeat links it,
or you attach it.

## A running process

A command that is already running, such as a deploy script started by hand,
can be recorded as a job so the board shows it and tidy keeps its task:

```sh
kitchn job add 48213 --log deploy.log --task acme-web-fix-the-login-redirect
```

kitchn only watches it. See [Background jobs](/docs/guides/jobs/).
