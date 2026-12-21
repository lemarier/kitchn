---
title: Settings
description: The fields of ~/.kitchn-rex/config.json, their defaults, and per-project overrides.
---

kitchn's settings live in `~/.kitchn-rex/config.json`. `kitchn setup` writes
them; `kitchn config` shows them, and `kitchn config edit` opens them in
`$VISUAL`, `$EDITOR`, VS Code or the system's editor. Without the file, kitchn
takes your first name and branch prefix from git's `user.name`, and so does a
file that leaves `owner` or `branchPrefix` out. Any other missing key keeps
its default. The board's Setup view edits the same file.

```json
{
  "owner": "Dana",
  "branchPrefix": "dana/",
  "stations": {
    "cook": { "agent": "claude" }
  },
  "minFreeGb": 50,
  "diskFloorGb": 10,
  "trimIdleHours": 2,
  "releaseAfterDays": 3,
  "processAlertMinutes": 30,
  "jobQuietMinutes": 30,
  "quietMinutes": 30,
  "askGuard": true,
  "memoryMaxBytes": 4096,
  "contextRefresh": true,
  "contextRefreshCommits": 50,
  "contextRefreshDays": 14,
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
| `owner` | your first name from git's `user.name` | The owner's name, as briefs and messages use it ("ask Dana"). |
| `branchPrefix` | `<first name>/`, else `kitchn/` | New branches start with this. |
| `stations` | see below | Which agent and model work each station (below). |
| `ghUser` | `gh`'s active account | The GitHub account kitchn and its agents use. |
| `skills` | none | Skills the briefs tell agents to use. A project's list replaces this one. |
| `minFreeGb` | `50` | Below this many GB free, or a tenth of the disk, idle build output is trimmed after 15 minutes instead of `trimIdleHours`, largest first. |
| `diskFloorGb` | `10` | Below this many GB free, every sous-chef and the System view are warned, with the biggest worktrees, at most every six hours. |
| `trimIdleHours` | `2` | Build output in a kitchn worktree where no agent runs, no process works, and no file changed for this many hours is trimmed. `0`: only when space is low. |
| `releaseAfterDays` | `3` | A finished, protected cook whose branch is pushed and this many days old is offered to the owner for release, with those whose pull request merged or closed. `0`: only merged or closed ones. |
| `leanDebug` | `false` | Line tables instead of full debug info in cooks' Rust builds. |
| `boardShare` | `80` | The board's share of the sous-chef's tab, in percent; the agent gets the rest, below it. |
| `buildJobs` | `0` | Parallel compile jobs per agent tab (`CARGO_BUILD_JOBS`). `0`: half the cores. |
| `testThreads` | `0` | Parallel tests per test binary (`RUST_TEST_THREADS`). `0`: a quarter of the cores. |
| `processAlertMinutes` | `30` | A process a task launched that runs longer is reported to its sous-chef, once. Nothing is stopped automatically. `0`: never. |
| `jobQuietMinutes` | `30` | A running background job (`kitchn job`) whose log has not changed for this long shows quiet on the board, and its sous-chef is told once. `0`: never. |
| `quietMinutes` | `30` | A working cook with no ping, screen change or question for this long is asked for a status; still quiet after as long again, its sous-chef is told. `0`: never. |
| `askGuard` | `true` | When the sous-chef or a cook ends a turn by asking in its terminal without `kitchn ask`, its stop hook sends it back once to ask through kitchn. `false`: never sent back. See [Questions](/docs/guides/questions/#the-ask-guard). |
| `memoryMaxBytes` | `4096` | The size cap of each project memory file and of the project context, in bytes. Past it, accepting an entry is refused and briefs include only this much. Must be above `0`. |
| `contextRefresh` | `true` | The heartbeat tells the sous-chef once when the accepted project context is stale. It fetches nothing and starts nothing. `false`: no notice. |
| `contextRefreshCommits` | `50` | The context is stale this many commits behind its branch (the local `origin/<default branch>`). At least `1`. |
| `contextRefreshDays` | `14` | Or this many days old with any new commit on its branch. At least `1`. |
| `denyNames` | none | Names that must never leave the house, such as clients: `kitchn land` refuses a commit whose message or added lines contain one, case ignored. Example: `["Acme Corp"]`. |
| `checkCommand` | none | The command `kitchn land` runs with `sh -c` in a clean checkout of the head when the repository's justfile has no `check` recipe. Without either, nothing lands. A project can set its own. |
| `commitCheckCommand` | none | The fast check `kitchn land` runs with `sh -c` on every commit before the pass, in a clean checkout. Unset, a repository with a `Cargo.toml` gets `cargo fmt --all --check && cargo check --all-targets -q`, and others get none. An empty string turns it off. A project can set its own. |
| `landBatch` | `8` | The most tasks one `kitchn land` lands together. `--ready` leaves the others for the next batch. At least `1`. |
| `landMinutes` | `120` | The longest one `kitchn land` runs, checks and pass included. Past it, what still runs is stopped and nothing is pushed. At least `1`. |
| `projects` | none | Per-project overrides, keyed by the checkout's folder name (below). |

## Stations

Each station takes an `agent` (`claude` or `codex`) and an optional `model`,
passed to the agent as `--model` as written.

| Station | Works | Default agent |
| --- | --- | --- |
| `sousChef` | The project's coordinator. A Claude sous-chef resumes its session by id; a Codex one reopens the session kitchn found in `~/.codex/sessions`, else starts again from its brief and journal. | Claude |
| `cook` | Cooks and their fix rounds (`kitchn cook`, `kitchn fix`). | Claude |
| `inspector` | Inspections (`kitchn inspect`). | The agent that did not write the result |
| `expediter` | Pull request reviews (`kitchn expedite`). | Codex |
| `commis` | Research and project context drafts (`kitchn research`, `kitchn context`). | Claude |
| `gardener` | Plans and issues (`kitchn plan`). | Claude |
| `pass` | The pass: judges a history before it is pushed, read only. | Claude |
| `quick` | Mechanical steps on a cook's branch (`kitchn fix --quick`, `kitchn tell --quick`). | The cook's agent |

An unset field falls back: the project's station, then the global one, then
kitchn's default. A `model` must look like a model name (`opus`,
`claude-opus-5-5`, `gpt-5.5`); kitchn refuses settings with anything else.

When no setting names a model, kitchn passes its own default for the station
and the agent that runs it:

| Station | On Claude | On Codex |
| --- | --- | --- |
| `sousChef` | `opus` | `gpt-6-sol` |
| `cook` | `opus` | `gpt-6-sol` |
| `inspector` | `opus` | `gpt-6-sol` |
| `expediter` | `sonnet` | `gpt-6-sol` |
| `commis` | `sonnet` | `gpt-6-sol` |
| `gardener` | `sonnet` | `gpt-6-sol` |
| `pass` | `sonnet` | `gpt-6-sol` |
| `quick` | `sonnet`, with `--effort low` | `gpt-6-luna` |
| issue drafter (`kitchn issue draft`, no station) | `sonnet` | — |

A station's model goes only with the station's agent: when `--agent` or the
inspector's choice runs the other agent, that agent gets its kitchn default.
Each run (a launch, a fix round, a reopened tab, a fallback to Claude) goes
in the house's run ledger (`runs.jsonl`) with its role, agent and model,
which `kitchn stats models` reads. When Codex cannot run a headless worker
and Claude takes over, Claude gets the station's Claude model.

`kitchn cook`, `inspect`, `expedite`, `research`, `plan` and `context` take
`--agent` and `--model` to override a station for one task; `kitchn fix`
takes `--agent` only. `kitchn new` takes neither: the sous-chef always comes
from the `sousChef` station.
`kitchn fix` uses the cook station's model when its agent is the station's.
The board's Setup view picks a model from Codex's `models_cache.json` or
Claude's aliases, and says where each station's value comes from, such as
`kitchn default (opus)`. Its "kitchn default" entry leaves the model unset; a
project whose global station names a model stores `"model": "kitchn"`, which
passes kitchn's default for whichever agent runs and takes no global model.
Its "agent default" entry, which shows the model that `ANTHROPIC_MODEL` or the
`model` key of Codex's `config.toml` or Claude's `settings.json` (under
`CLAUDE_CONFIG_DIR` when set) names, stores `"model": "default"`: no `--model`
is passed and no global model is taken. Setup only reads those files.

## Projects

`projects` overrides settings for one project, keyed by its checkout's folder
name the name the board shows. A project can set `ghUser`, `branchPrefix`,
`stations`, `skills`, `checkCommand` and `commitCheckCommand`; anything it leaves out keeps the global value.
`kitchn setup <project>` sets a project's GitHub account, branch prefix,
review guide and agents for you. `warmTarget` names one of the project's
worktrees whose build output the disk pass never trims, kept warm as a seed for
new cooks.

`reviewGuide` is a project's alone (default: none): a skill's name, or a file's
absolute path, that the project's reviews follow for their voice and for what
counts as a finding. The review brief tells Claude to load the skill as it is
installed in its own skills, and Codex to use its installed skill of that name;
for a file, either agent reads it where it is. kitchn only names the guide: it
never copies it into its own state or the repository. Where the guide differs
from kitchn's rules, kitchn's win: nothing is posted without your yes, and
nothing carries attribution.

```json
"projects": { "shop": { "reviewGuide": "team-review" } }
```

## Environment

These variables override the file:

| Variable | Overrides |
| --- | --- |
| `KR_BRANCH_PREFIX` | `branchPrefix` |
| `KR_MIN_FREE_GB` | `minFreeGb` |
| `KR_LEAN_DEBUG` | `leanDebug` (any non-empty value turns it on) |
