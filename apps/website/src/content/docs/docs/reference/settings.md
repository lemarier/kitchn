---
title: Settings
description: The fields of ~/.kitchn-rex/config.json, their defaults, and per-project overrides.
---

kitchn's settings live in `~/.kitchn-rex/config.json`. `kitchn setup` writes
them; `kitchn config` shows them, and `kitchn config edit` opens them in
`$VISUAL`, `$EDITOR`, VS Code or the system's editor. Without the file, kitchn
takes your first name and branch prefix from git's `user.name`.

```json
{
  "owner": "Dana",
  "branchPrefix": "dana/",
  "stations": {
    "cook": { "agent": "claude" }
  },
  "minFreeGb": 30,
  "processAlertMinutes": 30,
  "quietMinutes": 30,
  "projects": {
    "acme-web": {
      "branchPrefix": "acme/",
      "stations": { "cook": { "agent": "codex" } }
    }
  }
}
```

## Fields

| Field | Default | Meaning |
| --- | --- | --- |
| `owner` | your first name from git | The owner's name, as briefs and messages use it ("ask Dana"). |
| `branchPrefix` | `<first name>/`, else `kitchn/` | New branches start with this. |
| `stations` | see below | Which agent and model work each station (below). |
| `ghUser` | `gh`'s active account | The GitHub account kitchn and its agents use. |
| `skills` | none | Skills the briefs tell agents to use. A project's list replaces this one. |
| `minFreeGb` | `30` | Below this many GB free, warn and clean idle worktrees' build output. |
| `leanDebug` | `false` | Line tables instead of full debug info in cooks' Rust builds. |
| `boardShare` | `80` | The board's share of the sous-chef's tab, in percent; the agent gets the rest, below it. |
| `buildJobs` | `0` | Parallel compile jobs per agent tab (`CARGO_BUILD_JOBS`). `0`: half the cores. |
| `testThreads` | `0` | Parallel tests per test binary (`RUST_TEST_THREADS`). `0`: a quarter of the cores. |
| `processAlertMinutes` | `30` | A process a task launched that runs longer is reported to its sous-chef, once. Nothing is stopped automatically. `0`: never. |
| `quietMinutes` | `30` | A working cook with no ping, screen change or question for this long is asked for a status; still quiet after as long again, its sous-chef is told. `0`: never. |
| `projects` | none | Per-project overrides, keyed by the checkout's folder name (below). |

## Stations

Each station takes an `agent` (`claude` or `codex`) and an optional `model`,
passed to the agent as `--model` as written.

| Station | Works | Default agent |
| --- | --- | --- |
| `sousChef` | The project's coordinator. Claude only: it resumes by session id. | Claude |
| `cook` | Cooks and their fix rounds. | Claude |
| `inspector` | Inspections. | The agent that did not write the result |
| `expediter` | Pull request reviews. | kitchn's default |
| `commis` | Research. | kitchn's default |
| `gardener` | Planning and issue upkeep. | kitchn's default |

The `expediter`, `commis` and `gardener` stations are read by commands that
are still being ported to Rex.

`kitchn cook`, `kitchn inspect` and `kitchn fix` take `--agent` (and `cook` and
`inspect` take `--model`) to override a station for one task.

## Projects

`projects` overrides settings for one project, keyed by its checkout's folder
name, the name the board shows. A project can set `ghUser`, `branchPrefix`,
`stations` and `skills`; anything it leaves out keeps the global value.
`kitchn setup <project>` sets a project's GitHub account, branch prefix and
agent for you.

## Environment

These variables override the file:

| Variable | Overrides |
| --- | --- |
| `KR_BRANCH_PREFIX` | `branchPrefix` |
| `KR_MIN_FREE_GB` | `minFreeGb` |
| `KR_LEAN_DEBUG` | `leanDebug` (any non-empty value turns it on) |
