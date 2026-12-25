---
title: Settings
description: The fields of ~/.kitchn-rex/config.json, their defaults, and per-project overrides.
---

kitchn's settings live in `~/.kitchn-rex/config.json`. `kitchn setup` writes
them; `kitchn config` shows them, and `kitchn config edit` opens them in
`$VISUAL`, `$EDITOR`, VS Code or the system's editor. `kitchn config set`
changes one. Without the file, kitchn
takes your first name and branch prefix from git's `user.name`, and so does a
file that leaves `owner` or `branchPrefix` out. Any other missing key keeps
its default. A key kitchn does not know is ignored, and dropped the next time
kitchn saves the file. The board's Setup view edits the same file.

The file is JSON with camelCase keys. It lives in kitchn's home, `~/.kitchn-rex`
unless `KR_HOME` names another folder. kitchn refuses a file that is not valid
JSON, or whose values it cannot use safely (see [Checks](#checks)).

## Edit the settings

| Command | Does |
| --- | --- |
| `kitchn setup` | A form on a terminal (questions otherwise): your name, branch prefix, GitHub account, the low-disk warning, the station agents and models, and the Rex palette. Nothing is saved until you confirm. |
| `kitchn setup --yes` | Keeps the current settings and answers yes, for scripts. |
| `kitchn setup <project>` | Sets one project's GitHub account, branch prefix and agent. |
| `kitchn config` | Prints the file, its path and who works each station. If there is no file yet, it first writes one from git's defaults. |
| `kitchn config edit` | Opens the file in `$VISUAL`, `$EDITOR`, VS Code (`code --wait`) or the system's text editor, then checks it and says `saved` or why it is not valid. |
| `kitchn config get <key>` | Prints one setting as stored: a project's own value, else the global one. Nothing on standard output when it is not set. |
| `kitchn config set <key> <value>` | Sets one setting, under the same [checks](#checks) as setup. A key or value the settings do not have is refused, and nothing is written. |

Setup does not change the other fields. Set them with `kitchn config set` or
`kitchn config edit`.

A key is the field's path in the file: `minFreeGb`, `stations.cook.model`, or
`<project>.<field>` for one of a [project's own](#projects). Write
`projects.<project>.<field>` when a project has a global field's name. A value
is text, a number, `true` or `false`, or JSON for a list; `null` unsets an
optional field. You can set any of them; a sous-chef sets only its own
project's, and other workers none. A project's new `ghUser` drops its `commit`,
which kitchn then infers again.

```sh
kitchn config set acme-web.reviewGuide team-review
kitchn config set stations.cook.model opus
kitchn config set denyNames '["Acme Corp"]'
```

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
  "compactAtPercent": 60,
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
| `ghUser` | `gh`'s active account | The GitHub account (a login from `gh auth status`) kitchn and its agents use. A project with its own account gets a `gh` wrapper in its tabs. |
| `commit` | git's own settings | Who commits are by and how they are signed: `{"name": "…", "email": "…", "signing": {"sign": "off"}}`, or `"signing": {"sign": "key", "format": "ssh", "key": "…"}` (`openpgp`, `ssh` or `x509`); without `signing`, git's own signing settings. With `ghUser`, the project's [identity](/docs/reference/cli/#kitchn-identity). |
| `workersGh` | `"account"` | What `gh` is in workers' tabs: `"account"`, the project's account like the sous-chef's; `"none"`, a `gh` with no account. |
| `skills` | none | Skills the briefs tell agents to use. A project's list replaces this one. |
| `minFreeGb` | `50` | Below this many GB free, or a tenth of the disk, idle build output is trimmed after 15 minutes instead of `trimIdleHours`, largest first. |
| `diskFloorGb` | `10` | Below this many GB free, every sous-chef and the System view are warned, with the biggest worktrees, at most every six hours. |
| `trimIdleHours` | `2` | Build output in a kitchn worktree where no agent runs, no process works, and no file changed for this many hours is trimmed. `0`: only when space is low. |
| `releaseAfterDays` | `3` | A finished, protected cook whose branch is pushed and this many days old is offered to the owner for release, with those whose pull request merged or closed. `0`: only merged or closed ones. |
| `leanDebug` | `false` | Line tables instead of full debug info in cooks' Rust builds. |
| `boardShare` | `80` | The board's share of the sous-chef's tab, in percent; the agent gets the rest, below it. Values are held between `20` and `90`. |
| `buildJobs` | `0` | Parallel compile jobs per agent tab (`CARGO_BUILD_JOBS`). `0`: the cores shared among `maxActiveAgents` agents, at least 2. |
| `testThreads` | `0` | Parallel tests per test binary (`RUST_TEST_THREADS`). `0`: a quarter of the cores, at least 2. |
| `maxActiveAgents` | `0` | At most this many agents work at once. More wait in kitchn's queue and start by themselves, oldest first, when one finishes. `0`: half the cores, at least 2. See [Load](#load). |
| `loadThresholdPercent` | `150` | The 1-minute load average per core, in percent, above which new agents wait. Sustained over it, cooks' builds are slowed and then cooks are paused. `0`: the load never holds work back. |
| `slowAfterMinutes` | `3` | How long the load stays over its threshold before kitchn slows a cook's builds. Pausing waits twice as long. At least `1`. |
| `processAlertMinutes` | `30` | A process a task launched that runs longer is reported to its sous-chef, once. Nothing is stopped automatically. `0`: never. |
| `jobQuietMinutes` | `30` | A running background job (`kitchn job`) whose log has not changed for this long shows quiet on the board, and its sous-chef is told once. `0`: never. |
| `quietMinutes` | `30` | A working cook with no ping, screen change or question for this long is asked for a status; still quiet after as long again, its sous-chef is told. `0`: never. |
| `askGuard` | `true` | When the sous-chef or a cook ends a turn by asking in its terminal without `kitchn ask`, its stop hook sends it back once to ask through kitchn. `false`: never sent back. See [Questions](/docs/guides/questions/#the-ask-guard). |
| `memoryMaxBytes` | `4096` | The size cap of each project memory file and of the project context, in bytes. Past it, accepting an entry is refused and briefs include only this much. Must be above `0`. |
| `contextRefresh` | `true` | The heartbeat tells the sous-chef once when the accepted project context is stale. It fetches nothing and starts nothing. `false`: no notice. |
| `contextRefreshCommits` | `50` | The context is stale this many commits behind its branch (the local `origin/<default branch>`). At least `1`. |
| `contextRefreshDays` | `14` | Or this many days old with any new commit on its branch. At least `1`. |
| `compactAtPercent` | `60` | At a quiet moment, kitchn compacts a sous-chef's conversation once its context is this full, in percent. For Claude Code it is the percentage its status line gives, of the size at which it would compact by itself; for Codex, the tokens of its last request over its model's window. At most `100`. `0`: never. See [Working with the sous-chef](/docs/guides/sous-chef/#its-context). |
| `denyNames` | none | Names that must never leave the house, such as clients: `kitchn land` refuses a commit whose message or added lines contain one, case ignored. Example: `["Acme Corp"]`. |
| `checkCommand` | none | The command `kitchn land` runs with `sh -c` in a clean checkout of the head when the repository's justfile has no `check` recipe. Without either, nothing lands. A background job (`kitchn job`) running it, or one whose name or command says `check`, is a check: its sous-chef is told how it ended. A project can set its own. |
| `commitCheckCommand` | none | The fast check `kitchn land` runs with `sh -c` on every commit before the pass, in a clean checkout. Unset, a repository with a `Cargo.toml` gets `cargo fmt --all --check && cargo check --all-targets -q` on the commits that change more than documents, and others get none. An empty string turns it off. A project can set its own. |
| `landBatch` | `8` | The most tasks one `kitchn land` lands together. `--ready` leaves the others for the next batch. At least `1`. |
| `landMinutes` | `120` | The longest one `kitchn land` runs, checks and pass included. Past it, what still runs is stopped and nothing is pushed. At least `1`. |
| `projects` | none | Per-project overrides, keyed by the checkout's folder name ([below](#projects)). |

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
name, the name the board shows. Anything a project leaves out keeps the global
value. These are the only fields a project can set:

| Field | Overrides | Notes |
| --- | --- | --- |
| `ghUser` | `ghUser` | |
| `commit` | `commit` | `kitchn new` fills it in (`kitchn identity`). |
| `workersGh` | `workersGh` | |
| `branchPrefix` | `branchPrefix` | |
| `stations` | `stations` | Merged station by station and field by field, as above. |
| `skills` | `skills` | Replaces the global list; an empty list means no skills. |
| `checkCommand` | `checkCommand` | |
| `commitCheckCommand` | `commitCheckCommand` | |
| `reviewGuide` | none | A skill's name or a file's absolute path that the project's reviews follow. Project only; see below. |
| `warmTarget` | none | A path to one of the project's worktrees whose build output the disk pass never trims, kept warm as a seed for new cooks. Project only. |

Every other field is global. `kitchn setup <project>` sets a project's GitHub
account, branch prefix, review guide and agents for you.

```json
{
  "projects": {
    "acme-web": {
      "ghUser": "dana-acme",
      "branchPrefix": "acme/",
      "stations": { "cook": { "agent": "codex", "model": "gpt-6-sol" } },
      "skills": ["drafting"],
      "checkCommand": "npm test",
      "warmTarget": "/path/to/acme-web-warm"
    }
  }
}
```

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

## Checks

kitchn refuses to load settings when:

- a station's `model` does not look like a model name (letters, digits and
  `- . _ : [ ]`, at most 80 characters);
- `memoryMaxBytes` is `0`;
- `contextRefreshCommits` or `contextRefreshDays` is `0` (set `contextRefresh`
  to `false` to stop refreshes instead);
- `ghUser`, global or in a project, is not a GitHub login (letters, digits and
  single inner dashes, at most 39 characters);
- `compactAtPercent` is above `100`;
- `slowAfterMinutes` is `0` (set `loadThresholdPercent` to `0` to stop
  slowing builds instead).

## Environment

These variables override the file. They apply when kitchn loads its settings;
`kitchn config` shows the file as stored, without them.

| Variable | Overrides | Notes |
| --- | --- | --- |
| `KR_BRANCH_PREFIX` | `branchPrefix` | An empty value is ignored. |
| `KR_MIN_FREE_GB` | `minFreeGb` | A value that is not a whole number is ignored. |
| `KR_LEAN_DEBUG` | `leanDebug` | Any non-empty value turns it on. It cannot turn it off. |

kitchn reads these others. None of them has a settings field.

| Variable | Does |
| --- | --- |
| `KR_HOME` | kitchn's home, where `config.json`, task records and logs live. Default `~/.kitchn-rex`. Tabs and the watcher kitchn starts get it too. |
| `REX_BIN` | The `rex` program kitchn runs. Default: `rex` on `PATH`, then the copy inside Rex.app. See [Rex integration](/docs/reference/rex/). |
| `KR_CLAUDE_BIN`, `KR_CODEX_BIN` | The `claude` or `codex` program, by absolute path. Default: the first one on `PATH`. |
| `KR_NO_COW` | A non-empty value makes cook worktrees plain git worktrees even when [git-cow](https://github.com/gabrielkoerich/git-cow) is installed. git-cow is optional (`cargo install git-cow`): with it, a worktree shares its files with a template through copy-on-write clones. |
| `CLAUDE_CONFIG_DIR`, `CODEX_HOME` | Where kitchn looks for Claude Code's and Codex's own settings, sessions and usage. Defaults `~/.claude` and `~/.codex`. |
| `VISUAL`, `EDITOR` | The editor `kitchn config edit` opens. |
| `NO_COLOR` | Plain output, no colour. |

kitchn sets some variables for the agents and scripts it starts, such as
`KR_TASK`, `KR_PATH`, `KR_GH_DIR`, `KR_BOARD_NONCE` and `KITCHN_CALLER`. They
are internal: do not set them yourself. `kitchn land` removes every `KR_*`,
`REX_*`, `KITCHN_*` and `GIT_CONFIG_*` variable before it runs the checks.

## Load

The watcher reads the machine once a minute (`kitchn load --confirm`): the
1-minute load average per core, memory pressure and free disk. The board's
System view shows the reading, and `kitchn status` shows it when it is high.

- **Admission.** `kitchn cook`, `inspect`, `expedite` (one request started
  now), `fix`, `recover` and `adopt --start` start an agent only while fewer
  than `maxActiveAgents` work, the load is under `loadThresholdPercent` and
  memory pressure is not critical. When the load cannot be read, nothing
  starts ("load unknown"). Otherwise the command waits in the queue and
  prints its id (`queued-…`). Each start takes its slot at once, so two
  commands never share the last one, and holds it while its command runs.
  The watcher runs it once there is room, oldest first, at most two a
  minute. `--now` starts it anyway; only the owner and the sous-chef can use
  it. A cook's inspection of its own work runs on the cook's slot and never
  waits. `kitchn wait queued-…` waits for the task it starts, and
  `kitchn cancel queued-…` drops it before it starts.
- **Slowing.** When the load stays over the threshold for
  `slowAfterMinutes`, kitchn moves the build processes of one cook (cargo,
  rustc, node and what runs under them) to macOS's background band with
  `taskpolicy`, one cook a minute. Low-priority cooks go first, then the
  newest. Agents are never touched, and neither are processes a task did not
  launch. The builds go back to normal once the load falls under four fifths
  of the threshold; a process that cannot be restored stays listed as
  slowed, with the error, and is tried again each minute. Each change is
  noted in the task's feed and shown on the board as "slowed: load".
- **Pausing.** When the load stays over the threshold for twice
  `slowAfterMinutes`, kitchn pauses one cook at a time. It waits until the
  cook is idle at its prompt. A cook in the middle of a turn is first told
  to commit its work in progress and stop, and the pause waits up to 15
  minutes for that. kitchn then stops the build processes the cook launched
  and closes its tab, keeping its conversation. Once the load is calm and an
  agent slot is free, kitchn resumes the oldest paused cook in that same
  conversation. A cook with an open question or a push waiting for you is
  never paused. The board lists paused cooks under PAUSED with their place
  in the resume order.
- **Priority.** `kitchn priority <task> high|normal|low`. A high-priority
  task is never slowed or paused automatically.
