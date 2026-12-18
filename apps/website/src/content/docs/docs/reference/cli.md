---
title: CLI reference
description: Every kitchn command and its options.
---

The sous-chef and cooks run `kitchn` for you, so you rarely need most of these.
`kitchn --help` lists every command and `kitchn <command> --help` its options.

Commands that act on a repository take `-C <dir>`, a folder inside it
(default: the current one). Commands that a worker runs from its own tab,
such as `ask` and `ping`, default to that tab's task through `KR_TASK`.

`tidy`, `clean`, `heartbeat` and `watchdog` only say what they would do until
you pass `--confirm`.

## Set up

### `kitchn setup`

Set kitchn up: your settings, a check of the tools it needs, the standards,
and its palette in Rex. It asks before changing Rex.

```sh
kitchn setup [--yes] [<project>]
```

| Option | Does |
| --- | --- |
| `<project>` | A project, by its checkout's folder name as on the board: set its GitHub account, branch prefix and agent. |
| `--yes` | Keep current settings and answer yes, for scripts. |

### `kitchn config`

Show the settings, or open them in your editor (`$VISUAL`, `$EDITOR`, VS Code
or the system's editor). See [Settings](/docs/reference/settings/).

```sh
kitchn config [edit]
```

## Start a project

### `kitchn boot`

Start kitchn on this repository, or on a folder of repositories as a
[workspace](/docs/guides/code-hosts/#workspaces): say where it is hosted, start
the watcher, and open its sous-chef with the board in Rex. Run it again to
reopen them.

```sh
kitchn boot [-C <dir>]
```

### `kitchn souschef`

The project's sous-chef: start or reopen it (the default), say something to
it, turn it on or off, or list every project's.

```sh
kitchn souschef [ensure] [-C <dir>] [--force]
kitchn souschef tell <text> [-C <dir>] [--force]
kitchn souschef on | off [-C <dir>]
kitchn souschef list
```

| Subcommand | Does |
| --- | --- |
| `ensure` | Start or reopen it, with its board. |
| `tell <text>` | Type a line into it. A closed one is reopened with the line. |
| `on` | Turn it on again. |
| `off` | Turn it off and close its tab. |
| `list` | Every project's sous-chef, as JSON. |

`--force` starts it even after 3 starts in 10 minutes.

### `kitchn watch`

Run kitchn's Rex watcher: it follows events, hands finished inspections back
to their cooks, tidies finished panes, and watches disk space. `kitchn boot`
starts it.

```sh
kitchn watch [--tab]
```

`--tab` starts it in its own tab instead of this terminal.

## Cooks

### `kitchn cook`

Start a cook for an issue or a written task: a worktree on a new branch, and
the agent in a tab with its brief.

```sh
kitchn cook [options] <what>
```

| Option | Does |
| --- | --- |
| `<what>` | An issue number, or the task in words: `"rename the export settings page"`. |
| `-C <dir>` | A folder inside the repository, or a workspace folder. |
| `--repo <repo>` | In a workspace: the repository to work in. Otherwise write `"<repo>: <task>"`. |
| `--agent <claude\|codex>` | The agent. Default: the cook station in your settings. |
| `--model <model>` | The agent's model. Default: the cook station's. |
| `--base <ref>` | Start the branch from this instead of the default branch or a stack. |
| `--from <file>` | The task, written out instead of on the command line. |

### `kitchn inspect`

Have the other agent check a finished result, read only, in a pane under the
subject's tab.

```sh
kitchn inspect [--agent <claude|codex>] [--model <model>] <task>
```

`--agent` defaults to the agent that did not write it.

### `kitchn fix`

A fresh agent fixes a cook's branch from inspections, a review, pull request
threads or your note. At most two rounds without `--again`.

```sh
kitchn fix [options] <task>
```

| Option | Does |
| --- | --- |
| `--agent <claude\|codex>` | Default: the cook's. |
| `--from <task>` | A task whose output holds findings. Repeatable. |
| `--pr-threads` | Add the open pull request's unresolved review threads. |
| `--note <text>` | A note from you. |
| `--again` | Allow a third round or more. |

### `kitchn reopen`

Bring a closed cook's conversation back in a new tab.

```sh
kitchn reopen [--say <text>] <task>
```

`--say` is the first message the reopened cook gets.

### `kitchn done`

Mark a cook finished by hand: it counts as done and `tidy` closes its tab.

```sh
kitchn done <task> <why>
```

### `kitchn attach`

Tie a pull request to a cook by hand; the heartbeat then watches it.

```sh
kitchn attach <task> <pr>
```

### `kitchn protect`

Keep tasks' worktrees from cleanup until you decide on them. New cooks start
protected.

```sh
kitchn protect [--off] <task>...
```

`--off` lifts the protection.

<!-- ported commands go here -->

## Questions and orders

### `kitchn ask`

Ask a question, then stop. From a worker's tab it goes to the sous-chef; from
the sous-chef's tab, to you on the board's Questions tab. The answer is typed
into the asking tab.

```sh
kitchn ask [options] <text>
```

| Option | Does |
| --- | --- |
| `--task <task>` | The asking task. Default: `KR_TASK`. |
| `--option <text>` | An answer to offer. Repeat it: `--option "push it" --option "not yet"`. The board shows them as one-key picks. |
| `--recommend <n>` | Which option you recommend, from 1. |
| `--action <action>` | What a yes would do: `push`, `pr`, `restart`, `cleanup` or `decision`. For `push` and `pr`, the board shows the commits and files. |
| `--about <task>` | The task it is about, when not your own (a sous-chef asking about a cook). |

### `kitchn answer`

Answer a worker's open question: typed into its tab and recorded.

```sh
kitchn answer [options] <task> <text>
```

| Option | Does |
| --- | --- |
| `--by <sous-chef\|owner>` | Who answers. Default: `sous-chef`. `owner` also tells the sous-chef. |
| `--q <n>` | Answer only this question number. Default: all open ones. |
| `--relayed` | You said it in the sous-chef's tab and the sous-chef records it: kept as your answer, and not sent back to the sous-chef. |

### `kitchn tell`

Give a worker an order: typed into its tab, recorded in its feed.

```sh
kitchn tell <task> <text>
```

### `kitchn ping`

Note how a task goes in its activity feed, from an agent's tab. Also records
the commit, as a checkpoint.

```sh
kitchn ping [--task <task>] [--next <text>] <text>
```

`--next` says what the agent does next.

## Watch the work

### `kitchn status`

Open tasks and their state.

```sh
kitchn status [--json] [<task>...]
```

`--json` prints each record with its state and output path.

### `kitchn board`

A live board: one project's tasks, questions and sous-chef, or every
project's. See [The board](/docs/guides/board/).

```sh
kitchn board [<project>]
```

`<project>` is the checkout's folder name, such as `acme-web`.

### `kitchn peek`

A task's latest activity and screen, without opening its tab.

```sh
kitchn peek [--lines <n>] <task>
```

`--lines` sets how many screen lines to show (default 40).

### `kitchn brief`

The exact brief a task or a project's sous-chef was started with.

```sh
kitchn brief [--path] <task-or-project>
```

`--path` prints only where the briefs are.

### `kitchn next`

Which open issue to cook next, and why the others wait.

```sh
kitchn next [-C <dir>] [--json]
```

### `kitchn wait`

Wait until the tasks stop working. Without task ids, it waits on every open
task.

```sh
kitchn wait [--for <seconds>] [<task>...]
```

| Exit code | Meaning |
| --- | --- |
| `0` | They stopped working. |
| `10` | One is blocked. |
| `11` | One failed. |
| `124` | `--for` ran out. |

### `kitchn procs`

What each task launched (processes started in its worktree and their
children), with run time, CPU and memory.

```sh
kitchn procs [--json] [<task>]
```

### `kitchn stop`

Stop one process a task launched, and never anything else. The process id
comes from `kitchn procs`.

```sh
kitchn stop <task> <pid>
```

## Upkeep

The watcher runs most of these for you.

### `kitchn tidy`

Close finished panes: inspections with a saved result, and cooks that
finished, went quiet and asked nothing.

```sh
kitchn tidy [--confirm]
```

### `kitchn deliver`

Type a finished inspection into its cook's tab. The watcher does this.

```sh
kitchn deliver <inspection>
```

### `kitchn heartbeat`

Keep working cooks' activity current, ask quiet ones for a status, and tell
the sous-chef about ones that stay quiet.

```sh
kitchn heartbeat [--confirm]
```

### `kitchn watchdog`

Alert each task's sous-chef once about a process it launched that runs past
`processAlertMinutes`. It stops nothing.

```sh
kitchn watchdog [--confirm]
```

### `kitchn disk`

Free space and each open cook's build output.

```sh
kitchn disk [--log] [--guard]
```

| Option | Does |
| --- | --- |
| `--log` | Append the line to `disk.log`. |
| `--guard` | Under `minFreeGb`, notify and clean idle worktrees. |

### `kitchn clean`

Remove `target/` from worktrees whose worker is not running.

```sh
kitchn clean [--confirm]
```
