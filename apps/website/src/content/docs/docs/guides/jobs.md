---
title: Background jobs
description: Run long commands detached with kitchn job, how they show on the board and in the list, and who kitchn tells when a job ends, fails or goes quiet.
---

An agent that starts a long command in its tab loses it when the tab
closes, and nobody sees it. `kitchn job` runs it detached and records it, so
the board shows it. When it ends on its own, the agent that started it is told
how, and the sous-chef hears when it fails.

## Start a job

```sh
kitchn job start --name poster --log post.log -- ./scripts/post-updates.sh
```

```
job 1	poster (pid 48213) for acme-web-fix-the-login-redirect; log: /…/post.log
```

- Everything after `--` is the command and its arguments.
- `--log <file>` is required. Output and errors are appended to it. A
  relative path starts from the current folder.
- `--task <id>` names the owner: a task, or a project's sous-chef. It
  defaults to `KR_TASK`, which kitchn sets in its agents' tabs. From
  your own terminal, pass it. An unknown id is refused.
- `--name` is a short label for the board, one line, at most 60 characters.
  It defaults to the program's file name.

The command runs in its own process group, with input from `/dev/null` and
hang-ups ignored, so closing the tab does not end it. A small `sh` wraps
it and writes its exit code when it ends. That is how kitchn tells a clean
end from a failure. The command is stored with secrets redacted.

Each job is a record in the house's `jobs` folder, numbered from 1.

## List jobs

```sh
kitchn job list
```

```
  1  running          acme-web-fix-the-login-redirect poster  since 2026-12-21T09:14:02Z
     posted 12 of 40
```

One entry per job: its number, state, owner, name, start time and the last
line of its log. `(quiet)` follows the name of a quiet job. `--json` prints
the same as JSON. A job that cannot be read is reported as an error, not
skipped.

A job is in one of four states, read from the process list when you ask and
never stored:

| State | Meaning |
| --- | --- |
| `running` | Its process is alive and is the one recorded. A reused pid is another process. |
| `ended` | It exited with code 0. |
| `failed (exit N)` | It exited with a non-zero code. |
| `gone` | It is not running and how it ended is unknown. |

The last line shown is the last non-empty line of the log's end. Terminal
escapes and control characters are removed, secrets are redacted, and it is
cut at 200 characters.

## The log

The log is the file you gave to `--log`. The board and the list show only
its last line.

A cook's tab has a pane on its right that follows its running jobs: each
job's output under its name, then how it ended. kitchn opens it with the cook
and closes it with the cook. In any other terminal, follow a task's running
jobs with:

```sh
kitchn job output --task acme-web-fix-the-login-redirect
```

Terminal escapes are removed, secrets are redacted and blank lines are left
out. The file keeps everything.

## On the board

The board's Jobs view lists the jobs, running ones first, then newest first,
with each job's state, owner and last log line. The top line counts the
running ones. See [The board](/docs/guides/board/).

A running job also protects its task. While a job owned by a task runs, or
runs in the task's worktree, tidy does not close the task and dishwash does
not release its worktree. If the job records cannot be read, kitchn also
keeps the task, since one might be running.

## Stop a job

```sh
kitchn job stop 1
```

```
would stop job 1 (poster): TERM to its process group 48213, KILL after 10s; rerun with --confirm
```

Without `--confirm` it only says what it would do. With it, kitchn sends
TERM to the job's process group, so children end too, waits up to 10
seconds, then sends KILL to what is left. It refuses a job that is not
running, or whose pid no longer leads the recorded group.

kitchn stops only jobs it started. For a job recorded with `kitchn job add`,
it tells you to stop the process yourself.

## Forget a job

```sh
kitchn job forget 1
```

Removes the record of a job that no longer runs, and its exit code. A
running job is refused: stop it first.

## Record a process that already runs

```sh
kitchn job add 48213 --log deploy.log --name deploy
```

Records an existing process to watch only. It takes the same `--task`,
`--name` and `--log` options as `start`; `--log` names the file the process
writes to, since kitchn did not set it up. kitchn keeps the process's start
time, so a reused pid is not mistaken for it. It refuses a process of
another user, one already recorded, and one that is not running. Because
kitchn did not start it, there is no exit code: it ends as `gone`.

## When a job ends or goes quiet

When a job ends on its own, kitchn types a line into the tab of the agent
that started it, once: how it ended (`ended: exit 0`, `failed: exit 2`,
`gone`), the last log line and the log path. A job started with
`kitchn job start` sends it the moment it ends, even while that agent sits
idle. The watcher also checks every job once a minute: it sends the line
for a job recorded with `kitchn job add`, and any line that could not be
sent at once. If that tab is closed, the line waits until the task is
reopened. A job you stopped with
`kitchn job stop` sends nothing, to the agent or the sous-chef.

It also tells the owner's sous-chef, once each:

- **Failed.** A job that exited with a non-zero code. The message gives the
  job, its exit code, the last log line and the log path.
- **Checks.** A job that runs the project's checks, however it ended.
- **Quiet.** A running job whose log has not changed for `jobQuietMinutes`
  (30 by default; `0` turns it off). The message gives the minutes of
  silence and the last line, and names `kitchn job stop <id> --confirm`. It
  is sent again only after the log changed and went quiet again. A job
  with no log yet counts from its start.

Nothing is stopped automatically. A message that could not be delivered is
tried again on the next sweep. See
[Settings](/docs/reference/settings/) for `jobQuietMinutes`.

The sweep is `kitchn job sweep`, which the watcher runs. Run it by hand with
no flags to preview what it would tell.
