---
title: Rex integration
description: How kitchn uses Rex to open agents, show the board, watch panes and add its palette.
---

kitchn runs its agents in [Rex](https://www.superlogical.com/rex), the terminal
multiplexer from Superlogical. kitchn is not a Rex product. It uses Rex as an
ordinary client: it runs the `rex` command, and it runs one Lua script inside
Rex for events and timers. Without Rex, kitchn has nowhere to open a
sous-chef, a cook or the board. The landing page says
[why kitchn is built on Rex](/#why-rex).

## How kitchn finds `rex`

kitchn runs the `rex` program on every call. It picks the program in this order:

1. `REX_BIN`, when set and not empty.
2. `rex` on `PATH`.
3. The copy inside Rex.app, under
   `~/Library/Application Support/com.superlogical.rex/RexServer/Versions/Current/`.

The `rex` it runs speaks to the server `REX_SERVER` names, else to Rex's
default one. A pane inherits the environment its server was started with,
whose `REX_SERVER` may name another server, so kitchn sets `REX_SERVER` in
each pane it opens to the server that pane is on. It also records that server
in `pane-servers/` in its home, and asks it about the pane whichever server
the caller speaks to: one house can have panes on several servers. The
[watcher](#the-watcher) hears the events of the server it was started on, and
finds changes on the others at its regular sweep.

A call with no answer from Rex is an error. kitchn treats a pane as gone only
when it closed the pane itself, or when the pane's own server says so (exit
code 3, "block target not found"). While that server is down or refuses, or
when kitchn has no record of a pane that its own server does not have, the
pane may still run an agent: kitchn starts nothing in its place and says why.
If the pane is closed for good, the message gives the command that records
it.

Panes from before kitchn recorded servers are recorded by the first command
you run after the update, and `watch.log` says how many. A pane is recorded on
the server that lists it. One that no server lists counts as closed if every
server kitchn knows of answered and no process with a terminal was started in
it; if it was only kept open on a server kitchn did not know of, a command run
on that server finds it again. Any other stays unknown and is looked for again
by the next command, which waits at most three seconds for Rex. You can still
answer questions meanwhile, unless the system does not show kitchn which
processes were started in that pane: it then takes nobody for the owner.

## What kitchn creates

Rex has sessions, windows (tabs) and blocks (panes). kitchn uses them like this.

| What | Where | Label |
| --- | --- | --- |
| A project | One session, labelled with the project's folder name (`acme-web`), or the workspace folder's name for a [workspace](/docs/guides/code-hosts/#workspaces). kitchn opens a tab in the session when it exists, else creates it. | `acme-web` |
| The sous-chef | A tab in the project's session. | `sous-chef · acme-web` |
| The board | A pane split above the sous-chef's agent, with the board's share of the tab. | `board · acme-web` |
| A cook | A tab in the project's session. | `cook #12` for an issue, `cook: first four words` for a written task |
| A fix round | A tab. | `fix #12 (round 1)` |
| An inspection | A pane split below the work it inspects (40 percent), or a tab when that pane is gone. | `inspect (codex)` |
| A pull request review | A tab. | `expedite #34` |
| Research | A tab. | `research (claude)` |
| A plan | A tab named after the plan, with its research in panes beside it. | `plan: <slug>` |

Tabs and splits open without taking focus. Each opens with `--keep-open`, so
the pane stays when its program ends, and with its working directory and
environment set (below).

The board's share is the `boardShare` setting, held between 20 and 90 percent.
Rex keeps that share in the tab's layout, so a board opened in a tab you are
not looking at has it when you open the tab. In a tab the Rex app is showing,
the app's Autobalance splits setting (on by default) may even a new split out.
kitchn then sets the board's share again in place (`session.resize_pane`),
once, when it opens the board; the board keeps running. When Rex has no such
call or refuses it, the board stays open as it is and the sous-chef's feed says
why.

If Rex's answer to an open names no pane, kitchn lists the session's panes and
takes the one new pane with that label. If it finds none or several, it stops
and says the pane may be running; it leaves the task as starting. Settle it
with `kitchn done <task>` if no pane opened.

### What a pane gets

Every agent and board pane starts with these variables, set with `rex --env`:

| Variable | Is |
| --- | --- |
| `KR_TASK` | The task's id. The sous-chef's is `<project>-sous`. kitchn commands use it to know who is calling. |
| `KR_HOME` | kitchn's home. |
| `REX_SERVER` | The server the pane is on, so what runs in it asks that one. |
| `CARGO_BUILD_JOBS`, `RUST_TEST_THREADS` | From `buildJobs` and `testThreads`, so several agents do not take every core. |
| `GH_CONFIG_DIR` and git settings | The folder of the task's GitHub account, an empty one when it has none; git's credentials from it, and GitHub's SSH addresses turned into HTTPS ones. |
| `GH_TOKEN`, `GITHUB_TOKEN`, `GH_ENTERPRISE_TOKEN`, `GITHUB_ENTERPRISE_TOKEN` | Always empty: `gh` would prefer a token in them to the account. |
| `GIT_AUTHOR_*`, `GIT_COMMITTER_*` and git signing settings | The project's commit identity, when it has one. |
| `GIT_CONFIG_PARAMETERS` | In a worker's pane: turns commit signing off. [`kitchn fold`](/docs/reference/cli/#kitchn-fold) signs. |

kitchn also puts its own `PATH` in front of the pane's: Rex starts tabs from
its login environment, whose `PATH` can find other installs.

Rex itself sets `REX_BLOCK` in each pane to the pane's id. kitchn reads it to
check that a command such as `kitchn souschef reply` or `kitchn land
--reviewed` comes from the pane that owns the task. Commands kitchn runs for
the palette and the watcher clear it, so they do not pose as a pane.

On macOS the program starts at "utility" priority (`taskpolicy -c utility`),
so builds and tests yield to the apps you use.

## Starting and reopening

`kitchn new` starts the watcher if it is not running, then opens the project's
sous-chef and board. Run it again and it reopens what is missing; it does not
open a second one.

- A sous-chef whose tab is gone is opened again. Claude resumes by session id.
  Codex reopens the session kitchn finds in `~/.codex/sessions`, else starts
  again from its brief and journal.
- A tab Rex restored as a bare shell after a restart is closed and opened again.
- A board that is gone or keeps exiting is opened again, and so is one that
  runs a kitchn binary an install has replaced. After repeated
  exits, kitchn tells the sous-chef.
- A start that recorded no pane is left to finish for two minutes when
  keep-alive finds it (at once when you run `kitchn new`). Then kitchn adopts
  the one pane labelled `sous-chef · <project>`. Several such panes are an
  error: close the extras.
- At most three starts in ten minutes. Past that, `kitchn new` fails
  (`--force` overrides it), and the watcher raises one question on the board:
  reopen it, or leave it closed (which turns the sous-chef off).

`kitchn souschef off` closes the tab and stops reopening. `kitchn souschef on`
turns it back on. See [the sous-chef](/docs/guides/sous-chef/).

## After a Rex restart

The Rex server holds the sessions, so closing the Rex app stops nothing. When
the server itself restarts, Rex
[restores the tabs and panes](https://www.superlogical.com/rex/docs/features/session-restore),
and starts a program again only when the program said how and a trust rule in
`init.lua` accepts it.

kitchn reports how to resume each Claude Code or Codex it starts: the same
session, with kitchn's settings. `kitchn setup --rex-resume` shows the trust
rules for them and adds them to `init.lua`. Without the rules, an agent's pane
comes back as a shell, and kitchn reopens its sous-chef and board as above.
The rules keep the pane's GitHub account and commit identity. Rules an older
kitchn wrote do not keep them all, so kitchn then reports nothing to resume;
run `kitchn setup --rex-resume` again to update them.

A cook or a headless run (an inspection, a review) whose pane is only a shell
has stopped: `kitchn status` shows it failed, "only a shell is left in its
pane", and it no longer counts as an agent at work. The watcher takes a second
look before it says so, since Rex shows a shell for a moment before it brings
an agent back, then asks you what to do. `kitchn recover <task>` and
`kitchn reopen <task>` close the shell and resume the cook's conversation in a
new tab; `recover` runs an inspection again as its next round.

## Other machines

Rex can connect to servers on other machines, over SSH or Tailscale:
`rex hosts` lists them, and `rex -S <host>` runs a command on one. Rex's
[remote access guide](https://www.superlogical.com/rex/docs/linux/remote-access)
says how to set one up.

kitchn does not use this to place work. Its worktrees, records and agents are
on the Mac it runs on, and it has no setting for another host. A Rex app
elsewhere, such as an iPhone, can connect to that Mac and show the board.

## The watcher

`kitchn new`, a sous-chef start, a palette action and Rex itself, when its
server loads [the palette](#the-palette), start `kitchn watch --relay` in the
background, in its own process group. So it runs again after a reboot or a
restart of the server, and brings the boards back. The palette's start waits
up to two minutes for the server to answer. It runs `rex do watch.lua --all`: Rex's
own Lua runner, with kitchn's script. kitchn writes the script to
`~/.kitchn-rex/rex/watch.lua`, and rewrites it when kitchn changes. One
watcher serves every project and session. Its pid is in `watch.pid`; another
program that has that pid later does not count as the watcher. Its
events, redacted, go to `watch.log` and the board's System view. `watch.build`
names the kitchn binary it runs: once an install replaces that file, the next
keep-alive pass, `kitchn new` or `kitchn watch --background` restarts it.

The script reacts to Rex events and runs these timers. All the deciding is
kitchn's; the script only calls `kitchn`.

| Trigger | What happens |
| --- | --- |
| `terminal.program_status_changed` on a task's pane | Re-reads that task's state (`kitchn status --record`). |
| Every 30 seconds | The same, for every task. |
| A task becomes done, failed or blocked | A macOS notification (`osascript`), the task's tab marked unread, and a line to the project's sous-chef. |
| An inspection becomes done | `kitchn deliver` hands it back to its cook. |
| Every 20 seconds | Sends each project's batched events to its sous-chef (`kitchn souschef notice`). A closed sous-chef is reopened with them. |
| `block_closed` | `kitchn souschef ensure --all --closed <pane>`: reopens a sous-chef whose pane just closed. |
| Every minute | `kitchn souschef ensure --all` (keep-alive), `kitchn tidy --confirm`, `kitchn watchdog --confirm`, `kitchn job sweep --confirm`. |
| Every 5 minutes | `kitchn heartbeat --confirm`, `kitchn disk --tend` (also once, 5 seconds after the watcher starts), and `kitchn next --json` for each repository with open work. |

Marking a tab unread runs `rex do client.tab.unread`. It needs Remote Control
on in Rex Settings, General. Without it, the watcher logs one warning and
stops trying. The board's "go to tab" key needs the same setting to switch
the Rex app to the task's tab; without it, the pane is focused in Rex but the
app does not switch.

If `kitchn` is missing at the path the script was written for, the watcher
logs it once and does nothing until it is there.

## The palette

`kitchn setup` writes `~/.kitchn-rex/rex/kitchn.lua`, kitchn's actions for
Rex's command palette. It then asks before adding this block to
`~/.config/rex/init.lua`, after saving the old file as `init.lua.before-kitchn`:

```lua
-- >>> kitchn (managed by kitchn setup; edit outside this block)
dofile("/path/to/.kitchn-rex/rex/kitchn.lua")
-- <<< kitchn
```

Setup replaces this block in place on each run, and comments out an older
hand-written `dofile` line for the same file. Reload Rex's config to see the
actions. `kitchn setup --yes` loads the palette without asking.

Each action works on the repository of the focused pane. Picking an item is
the approval for that one launch. Nothing there pushes, posts or merges.

| Action | Does |
| --- | --- |
| `kitchn: Cook issue…` | Lists open issues from `kitchn next`, then starts a cook, or goes to its tab, or offers an inspection or a fix round. |
| `kitchn: Review PR…` | Picks an open pull request and starts a review. |
| `kitchn: Plan…` | Starts a plan with research. |
| `kitchn: Plan → issues…` | Turns a plan into issues, after you confirm them. |
| `kitchn: New issue…` | Creates an issue, or drafts one with Claude. |
| `kitchn: Clean build output` | After you confirm, removes `target/` from worktrees whose worker is not running (`kitchn clean --confirm`). |
| `kitchn: Workers` | Goes to a worker's tab, opens its result, has the other agent inspect it, or releases it. |

The actions run `kitchn` in the background, with a macOS notification when
they start and end, and log to `~/.kitchn-rex/palette.log` (owner-only,
secrets removed). The repository groups the palette offers are listed at the
top of `kitchn.lua`. The script uses the `kitchn` binary that wrote it;
`KITCHN_BIN` overrides.

## Settings kitchn passes to the agents

kitchn starts Claude Code and Codex with settings of its own for that run. It
does not change your `~/.claude` or `~/.codex` files.

For Claude Code, `--settings` carries:

- hooks on `SessionStart`, `PreToolUse`, `PostToolUse`, `Stop` and
  `UserPromptSubmit`, each running `kitchn hook <phase>`. They record what the
  agent launches, when it is idle and what it said last, and which pane is the
  sous-chef's;
- `promptSuggestionEnabled` and `awaySummaryEnabled` off, and the
  `next-steps@claude-community` plugin off: nobody reads them in an agent's
  tab, and they cost tokens;
- a status line, `kitchn statusline`. It saves Claude's rate limits for the
  board, then runs your own `statusLine` command from your Claude settings
  (`CLAUDE_CONFIG_DIR`, else `~/.claude`) and prints its output. A project's
  own status line is not run. Your line gets Claude's usual input on stdin,
  and `KR_STATUSLINE` is set while it runs so a loop cannot start.

For Codex, kitchn passes `-c hooks.PreToolUse=…`, `hooks.PostToolUse`,
`hooks.Stop` and `hooks.UserPromptSubmit` for `kitchn hook`, and
`--dangerously-bypass-hook-trust`. Codex runs only hooks you trusted; the flag
lets the run use kitchn's own hooks, which are set for that run only.

kitchn reads state back from Rex with `rex block call program_status` (the
agent's own status records), `block call process` (whether the agent still
runs), `capture` (the end of the screen), and `block ls` / `window ls`. It types
into a pane with `rex send` and `send-key enter`, and only after it has
confirmed that the agent runs in that pane.

## The iPhone

kitchn has no phone app and no network service of its own. The board is a
program in a Rex pane, so any Rex client shows it, including Rex on iOS.
Where the pane is narrower than 60 columns, the board switches to a phone
layout: every key shows on the key bar over as many rows as it needs, taps
select items and press keys, and the views that do not fit the tab row, with
System, sit behind a More tab.

## Rex's own commands

kitchn uses these `rex` commands: `new`, `window new`, `split`, `focus`,
`send`, `send-key`, `capture`, `session ls`, `session list`, `window ls`,
`block ls`, `block inspect`, `block close`, `block call`, `client ls`, and
`do`. Rex documents them at
[superlogical.com/rex](https://www.superlogical.com/rex).
