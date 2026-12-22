# kitchn

**Close the drive-thru. Open a kitchen.**

Right now you're the whole kitchen. Six agents, one of you: you take every
order, read every diff, decide what's good enough, merge at midnight and clean
up worktrees in the morning.

kitchn turns your coding agents into a brigade. Every issue goes to a station
with one owner. The other agent inspects the finished work, read only, and
nothing leaves the pass until you say yes to that one action. The agents
(Claude Code, and Codex for second opinions) run in Rex terminal tabs beside
you, and kitchn works with GitHub, GitLab and Azure DevOps.

[getkitchn.com](https://getkitchn.com) · [Your first kitchen](https://getkitchn.com/docs/start/quickstart/) · [Docs](https://getkitchn.com/docs/start/introduction/)

## Why I built this

I co-founded Popcorn Time, ran VPN.ht for 50,000 users on 150+ servers, and
built Tauri's updater. I was a founding member of Tauri's board and now build
with Tauri at CrabNebula.

In the ten months to September 2026, my agents merged 797 pull requests and
3,500+ commits across 28 repositories.

I watched every one of them. The agents could write the code. What broke was
everything around it:

- two agents pushing to the same branch,
- an approval that still counted after the head moved,
- a green pull request nobody independent had actually checked,
- a cleanup script one command away from deleting unpushed work,
- and me, at midnight, being the only process there was.

Then I heard Lauren Tan in [an interview about working with agents](https://x.com/0xShoopy/status/2104537178571153664):
*"I like to call it the Michelin kitchen because I think it's not a factory…
how do we get quality at scale?"* And on trust: watch the agent work, correct
it, turn what you corrected into a skill, and only then let it run on its own.
That was the missing piece. Speed was never the problem. Trust that's earned,
step by step, with evidence, was.

kitchn is that Michelin kitchen, built as a product: one owner per task, an
independent check at the exact commit, cleanup only with proof, and nothing
sent out without your yes.

— [David Lemarier](https://lemarier.ca)

> [!NOTE]
> kitchn is in development and changes quickly. It runs on macOS with Rex,
> from a release binary or a source build (below); there is no crates.io
> release.

## The brigade

| Station | Job |
| --- | --- |
| Owner | You. Sets house policy and makes the calls evidence can't. |
| Sous-chef | Picks eligible issues, respects dependencies, supervises the cooks. |
| Station cook | Implements one owned task, inside its paths and authority. |
| Commis | Bounded prep and research for a station. |
| Expediter | Checks the exact head against checks, reviewers and findings. A green build is not enough. |
| Inspector | Checks finished work independently of its author, read only. |
| Pass | Judges the history a landing would push, read only. A send back blocks it. |
| Gardener | Turns a goal into a plan, then into issues once you approve them. |
| Dishwasher | Reclaims worktrees only with positive proof they're finished. Keeps anything uncertain. |

Each [role card](roles/) lists what the station owes as evidence and the line it
can't cross.

## How it works

Each repository you start with `kitchn new` gets a **sous-chef**: an agent
(Claude Code unless you choose Codex) in its own Rex tab, with a live
**board** above it. You tell the sous-chef what you want, or press `n` on the
board. It starts a **cook** per task: a fresh worktree on a new branch and an
agent in its own tab, briefed with the issue or your words.

When a cook has a question, it asks the sous-chef; what the sous-chef can't
answer lands on the board's Questions tab for you. Finished work is inspected
by the other agent, read only, before anything is pushed; `kitchn land` then
pushes a reviewed branch through fixed checks. The watcher keeps the board
current, delivers inspections, and closes tabs that are done.

Worktrees start warm on macOS (a cook's, new, adopted or reopened, a restored
one, an expediter's): `target/` is a copy-on-write clone of the nearest warm
build output (the project's `warmTarget`, a settled task's, or the one kept
with `kitchn warm keep`), and unchanged files take the mtimes that build saw,
so Cargo compiles only what differs. A target being built is passed over;
where the disk cannot clone, it builds cold rather than copy.

A folder of several checkouts (a client with many repositories, say) starts as
one **workspace**: one sous-chef and board, cooks in whichever repository a
task names.

## What stays true

- **Nothing happens because you installed it.** Installing kitchn starts no
  agent. `kitchn new` starts the sous-chef, and it asks before every launch.
- **Every outward action needs your yes.** Push, PR, comment, label or
  cleanup: the sous-chef names the exact action and asks. A yes covers that
  one action, never the next. No station merges a pull request; you do.
- **Approvals cover one commit.** When a pull request's head moves, earlier
  reviews no longer count.
- **One writer per branch.** A cook never shares a branch with another.
- **Cleanup only with proof.** Worktrees with unpushed work are kept; you
  decide on them.
- **Missing evidence counts as failure.** A cook that ended without a report
  failed; a check nobody saw did not pass.

## Quick start

**1. What you need.**

- macOS with the Rex terminal app installed.
- [Claude Code](https://claude.com/claude-code) (`claude`), logged in.
  [Codex](https://github.com/openai/codex) is optional, for inspections.
- git. To build from source, also rustup and [just](https://just.systems).
- The CLI for where your code lives: `gh` for GitHub, `glab` for GitLab, or
  `az` with the `azure-devops` extension for Azure DevOps, logged in. A
  repository without a remote works too, with written tasks only.

**2. Install.** On Apple Silicon or Intel:

```sh
curl -fsSL https://getkitchn.com/install.sh | sh
```

To read the script before it runs:

```sh
curl -fsSLO https://getkitchn.com/install.sh
less install.sh
sh install.sh
```

It installs the latest release's binary into `~/.local/bin` after checking it
against the release's SHA256SUMS, and says how to add that folder to your
`PATH` if it isn't there.
Set `KITCHN_VERSION` (`... | KITCHN_VERSION=0.0.1 sh`) for a given release, or
`KITCHN_INSTALL_DIR` for another folder. It checks for Rex and git and stops
if either is missing.

Or build from source, into `~/.cargo/bin`:

```sh
git clone https://github.com/lemarier/kitchn && cd kitchn
just install
```

**3. Set up.** Run this in a Rex tab. It writes your settings to
`~/.kitchn-rex/config.json`, checks the tools above, and installs kitchn's
skill (built into the binary) under `~/.kitchn-rex/skill`. It asks before
linking `~/.claude/skills/kitchn-rex` (and Codex's, if installed) to it and
before adding its palette to Rex; a folder or link of your own there is left
alone. After an upgrade, `kitchn setup --check` shows whether the skill
matches the binary and `kitchn setup` updates it.

```sh
kitchn setup
```

`kitchn setup --rex-resume` lets Rex bring kitchn's agents back after it
restarts, with kitchn's settings and hooks. It shows the trust rules and the
change to `~/.config/rex/init.lua` and writes them, with a backup, only on a
yes. The rules accept kitchn's own commands, word for word, in its worktrees
and your projects' folders.

Its Stations section picks who works each post (sous-chef, cook, inspector,
expediter, commis, gardener, the pass, and quick for mechanical steps): an
agent, claude or codex (unset keeps kitchn's default), and a model, passed to
the agent as `--model` as written. A station's `subagentCap` (1 to 16, default
3) is how many subagents of its own the post's agent may run at once: kitchn
sets Claude's `CLAUDE_CODE_MAX_CONCURRENT_SUBAGENTS` and Codex's
`agents.max_concurrent_threads_per_session` to it, and the cook, fix,
inspection and sous-chef briefs say to fan out reading only, never edits,
commits, builds or tests. `kitchn setup <project>` sets a project's own
stations, which override the global ones field by field; `kitchn config` lists
who works each post. A Codex sous-chef reopens its Codex session
(`codex resume`) once kitchn has found it in `~/.codex/sessions`; otherwise it
starts again from its brief and journal.

### Settings

`~/.kitchn-rex/config.json` (`kitchn config edit`). A missing key keeps its
default. These are the ones you may want first;
[Settings](https://getkitchn.com/docs/reference/settings/) covers others, such
as those for landing and load.

| Key | Default | Does |
| --- | --- | --- |
| `owner` | from git | The owner's name, as briefs and messages use it. |
| `branchPrefix` | `<name>/` | New branches start with it. `KR_BRANCH_PREFIX` overrides. |
| `stations` | kitchn's | Which agent and model work each post (see above). |
| `minFreeGb` | `50` | Below this many GB free (or a tenth of the disk), idle build output is trimmed after 15 minutes, largest first. `KR_MIN_FREE_GB` overrides. |
| `diskFloorGb` | `10` | Below this many GB free, the sous-chefs and the System view are warned with the biggest worktrees. |
| `trimIdleHours` | `2` | Build output in a worktree no agent or process works in, unchanged this long, is trimmed; 0: only when space is low. |
| `releaseAfterDays` | `3` | A finished, protected cook whose branch is pushed and this old is offered for release; 0: only merged or closed ones. |
| `leanDebug` | `false` | Line tables instead of full debug info in cooks' Rust builds. `KR_LEAN_DEBUG` overrides. |
| `warmDir` | `~/.kitchn-rex/warm` | Where `kitchn warm keep` keeps each repository's seed build output, as `<project>/<repo>/`. |
| `boardShare` | `80` | The board's share of a sous-chef tab, in percent. |
| `buildJobs` | `0` | Parallel compile jobs per agent tab; 0: the cores shared among the agents allowed at once (`maxActiveAgents`), at least 2. |
| `testThreads` | `0` | Parallel tests per test binary; 0: a quarter of the cores. |
| `processAlertMinutes` | `30` | A process a task launched that runs longer is reported to its sous-chef once; 0: never. |
| `localCheckMinutes` | `15` | Minutes of checks a cook runs on its own machine; longer ones are left to CI and named in its report. `kitchn land` still runs the full checks. A project's own value overrides it. |
| `quietMinutes` | `30` | A quiet cook is asked for a status after this long, its sous-chef told after as long again; 0: never. |
| `askGuard` | `true` | When a sous-chef, cook, gardener or issue drafter ends a turn by asking in its terminal without `kitchn ask`, its stop hook sends it back once to ask through kitchn. `false` turns it off. The one-shot expediter, commis and inspector are never sent back. |
| `memoryMaxBytes` | `4096` | Each project memory file's size cap, and the project context's. |
| `contextRefresh` | `true` | The heartbeat tells the sous-chef once when the accepted project context is stale (against the local `origin/<default>`; it fetches and starts nothing); `false`: it says nothing. |
| `contextRefreshCommits` | `50` | The accepted context is stale this many commits behind its branch. |
| `contextRefreshDays` | `14` | Or this many days old with any new commit. |
| `headlessBudgetUsd` | none | The most a headless Claude run (expediter, commis, inspector, pass) may spend, as `"2.50"`; passed as `--max-budget-usd`. None: no cap. |
| `ghUser` | none | The GitHub account kitchn and its agents use; none: gh's active account. |
| `skills` | none | Skills the briefs tell agents to use. |
| `projects` | none | Per-project overrides (stations, skills, `warmTarget`: a worktree whose build output is never trimmed), by the checkout's folder name. |

**4. Start a repository.**

```sh
cd /path/to/your/repository
kitchn new
```

kitchn says where the repository is hosted, starts its watcher, and opens the
sous-chef with the board. Run it again any time to reopen them.

## Working with kitchn

Talk to the sous-chef in its tab: "cook #42", "fix the flaky login test",
"what should we do next?". It asks before it starts anything.

On the board:

| Key | Does |
| --- | --- |
| `n` | Start a cook: an issue number, or what to do in words. In a workspace, start with the repository: `web: fix the footer`. |
| `j` / `k` | Move through the list. |
| Enter | Answer the focused question, or open the focused task. |
| `o` | Jump to the focused task's tab. |
| `/` | Search; `f` shows needs you and working, needs you only, or everything. |
| `r` | Refresh. |
| `q` | Quit the board (the agents keep running). |

The list starts with what needs you. When a sous-chef asks you something, it
is there: pick an answer with its digit, press Enter, and Enter again in the
confirm box to send it, or just tell the sous-chef in its tab; it records your
answer either way.

## The CLI

The sous-chef and cooks run `kitchn` for you, so you rarely need it. A few
you may want:

```sh
kitchn status            # open tasks and their state
kitchn board             # every project's board
kitchn peek <task>       # a task's latest activity and screen
kitchn expedite <pr>     # review a pull request at its exact head, read only
kitchn adopt <pr>        # take an open pull request on as a task (GitHub only)
kitchn land <task>       # push a reviewed branch onto its target, once every check holds
kitchn identity show     # the project's account, and who its commits are by
kitchn todo list         # what only you can do
kitchn souschef tell 'text'   # message this project's sous-chef: delivered or queued, with an id
kitchn souschef messages      # what it sent and received, read or not, and the replies
kitchn stats time [<task>]    # where each task's time went: build, test, think, wait, idle
kitchn wait-proc <pid>        # wait for a task's own process to exit: its code and log tail
kitchn config            # show or edit your settings
kitchn context           # draft a project overview for every brief
kitchn context show      # the accepted one and the draft, as a diff
kitchn context accept <task>@<hash>   # or: kitchn context reject <task>@<hash> --why '...'
```

A research, review or inspection run that ends tells its sous-chef in one
line.

A cook whose checks still run in a `kitchn job` when it commits starts its
inspection at once with `kitchn inspect <task> --checks <job>`: the findings
reach it with the checks' result once both have finished.

When a finished cook's branch fast-forwards its target with every commit
signed by the project identity, its sous-chef is told at once and the board
row reads "ready to land"; kitchn reads git for this and lands nothing
itself. `watch.log` keeps the result of each such check, with the reason when
the branch was not ready.

`kitchn --help` lists every command.

## Repository layout

| Path | Contents |
| --- | --- |
| `crates/kitchn` | The `kitchn` executable: new, cooks, the board, the watcher, and the GitHub, GitLab and Azure DevOps hosts. |
| `crates/kitchn-core` | Task records, settings, the Rex client, and the brief templates. |
| `skills/kitchn-rex/` | The agent skill and kitchn's Rex scripts. |
| `roles/` | The role cards and the engineering standards (`roles/standards/`). |
| `apps/website/` | getkitchn.com (Astro Starlight), deployed from CI on merge to `main`. |

## Development

Read [CONTRIBUTING.md](CONTRIBUTING.md) and [AGENTS.md](AGENTS.md) first. You
need rustup, Python 3.11+, just, actionlint and shellcheck; the website also needs Node
22.12+ and pnpm.

```sh
cargo fetch --locked   # checks run offline after this
just check             # fmt, clippy, tests, install.sh, change notes, build, docs, MSRV, workflow lint
just website-check     # website only; kept out of `just check`
```

`just --list` shows every recipe.

## Security

Report vulnerabilities privately as described in [SECURITY.md](SECURITY.md).

`just check` is offline and does not audit dependencies. The security workflow
runs cargo-deny and zizmor on pushes to `main`, on pull requests, and weekly.
To run them locally, install both and run `just security` with a repository-scoped
`GH_TOKEN`.

Never commit credentials or private operational records.

## Acknowledgements

The kitchen is Lauren Tan's ([@poteto](https://x.com/poteto)) idea: a Michelin
kitchen, not a software factory, where quality holds at scale and agents earn
trust gradually. kitchn builds that idea into a tool.

The engineering skills kitchn is developed with adapt
[pstack](https://github.com/cursor/plugins/tree/main/pstack), also by Lauren
Tan: its `interrogate`, `arena` and `swarm` skills and its overnight-run
guidance, under pstack's MIT license. Those notices move with the skills when
they come into this repository.

## License

Kitchen-authored material is copyright lemarier, licensed under
[MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option. Files
adapted from other projects keep their notices: see [NOTICE.md](NOTICE.md) and
[roles/standards/NOTICE.md](roles/standards/NOTICE.md).
