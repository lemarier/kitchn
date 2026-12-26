---
title: CLI reference
description: Every kitchn command and its options.
---

The sous-chef and cooks run `kitchn` for you, so you rarely need most of these.
`kitchn --help` lists every command and `kitchn <command> --help` its options.
`kitchn --version` prints the version.

Commands that act on a repository take `-C <dir>`, a folder inside it
(default: the current one). Commands that a worker runs from its own tab,
such as `ask` and `ping`, default to that tab's task through `KR_TASK`.

`tidy`, `dishwash`, `clean`, `heartbeat` and `watchdog` only say what they
would do until you pass `--confirm`.

This page follows `kitchn --help` and each command's `--help` for kitchn
0.0.2.

## Set up

### `kitchn setup`

Set kitchn up: your settings, a check of the tools it needs, the standards,
kitchn's skill, and its palette in Rex. It asks before linking the skill for
Claude and Codex and before changing Rex.

```sh
kitchn setup [--yes | --check | --rex-resume] [<project>]
```

| Option | Does |
| --- | --- |
| `<project>` | A project, by its checkout's folder name as on the board: set its GitHub account, branch prefix and agent. |
| `--yes` | Keep current settings and answer yes, for scripts. |
| `--check` | Only report: the tools, the installed skill next to this kitchn's version, its links and the palette. |
| `--rex-resume` | Show the trust rules that let Rex bring kitchn's agents back after it restarts, and the change to Rex's `init.lua`; Rex checks them, and they are added, with a backup, only on a yes. |

### `kitchn config`

Show the settings, open them in your editor (`$VISUAL`, `$EDITOR`, VS Code or
the system's editor), or get or set one by its key, such as `minFreeGb` or
`<project>.reviewGuide`. See [Settings](/docs/reference/settings/).

```sh
kitchn config [edit]
kitchn config get <key>
kitchn config set <key> <value>
```

## Start a project

### `kitchn new`

Start kitchn on this repository, or on a folder of repositories as a
[workspace](/docs/guides/code-hosts/#workspaces): say where it is hosted, start
the watcher, and open its sous-chef with the board in Rex. Run it again to
reopen them. On GitHub it also infers the project's
[identity](#kitchn-identity) when it has none.

```sh
kitchn new [-C <dir>]
```

It also says when the checkout's default branch is behind origin ("main is 78
behind origin") and puts a fast-forward question on the board. Only your
"fast-forward" runs it, and only on the default branch with no uncommitted
changes and nothing origin lacks (`git merge --ff-only`); otherwise kitchn says
why it will not. No other branch is touched.

### `kitchn account`

The GitHub accounts signed in for kitchn, each in a private folder of its own.
Adding and removing are yours alone, in your own terminal.

```sh
kitchn account add github [<login>]
kitchn account list
kitchn account check [github] [<login>]
kitchn account remove github <login>
```

| Command | Does |
| --- | --- |
| `add` | Runs `gh auth login` in the account's folder, then asks GitHub who signed in. With a login, anyone else is refused and nothing is kept. Again for an account replaces its login. |
| `list` | Each account and the projects that use it. |
| `check` | Asks GitHub whether each account's login works and is its own, those your projects name included. Fails, with the fix, when one is not. |
| `remove` | Deletes an account's folder. Refused while a project, an open task or a sous-chef uses it. |

A task and a sous-chef keep the account they started with when they are
reopened, whatever the project uses since. `kitchn identity set`,
`kitchn config set` and Setup give the sous-chef the new one from its next
start.

### `kitchn identity`

The project's identity: the GitHub account kitchn uses for it and who its
commits are by. `kitchn new` and the board's Setup infer it: the
[signed-in account](#kitchn-account) that can push to the repository, that account's primary verified
email (else its `<id>+<login>@users.noreply.github.com` address) and its name.
When several accounts can push, name one with `kitchn identity set --account`.

When git signs commits here and the signing key says whose it is (a gpg key's
user IDs, or the addresses git's `gpg.ssh.allowedSignersFile` gives an SSH
key), the email is one the key has: the account's primary one, another
verified one, its noreply address, then git's `user.email`. kitchn says so
when it is not the usual one. When the key has none of them, or kitchn
cannot read the key, it saves the account but no name and email, and says how
to set them.

Signing is part of the identity. Your signing setup is kept when GitHub would
verify it for the project's email: a gpg key with a user ID carrying that
email, or an SSH key that is one of the account's signing keys. Otherwise the
board asks: sign with an SSH key already on the account, another gpg key that
has the email, or don't sign. kitchn reads only public keys; it never makes a
key, changes a keyring or reads a private key. kitchn never runs
`gh auth switch` and never writes your global git config: each `gh` call runs
from the account's own folder, and kitchn's tabs commit as the identity.

```sh
kitchn identity show [-C <dir>]
kitchn identity infer [-C <dir>]
kitchn identity set [-C <dir>] [--account <login>] [--name <name>] [--email <email>] [--sign <how>]
kitchn identity check [<task>] [-C <dir>]
kitchn identity worktree-config [-C <dir>] [--confirm]
```

| Command | Does |
| --- | --- |
| `show` | The account, the commit name and email, how worktrees get them, and whether workers may use `gh`. |
| `infer` | Fills in what the identity lacks; names the accounts when several can push. Fails when no email fits the signing key or the key cannot be read. |
| `set` | Sets it. An account alone takes its name and email from GitHub. `--sign` is `off`, or `openpgp:<key id>`, `ssh:<.pub file or key::<public key>>` or `x509:<key>`. |
| `check` | Lists commits unique to the branch that do not match the identity, and fails if any: an author or committer who is someone else, a commit that is not signed when the identity signs, one whose signature is bad, expired or by a revoked key, or one signed with a key that doesn't match the email or isn't the configured gpg key. Without a task: the checked-out branch against the default base. |
| `worktree-config` | Shows, then with `--confirm` does: sets `extensions.worktreeConfig` in this repository so each kitchn worktree keeps the identity in its own `config.worktree`. Until then, kitchn's tabs get it through `GIT_AUTHOR_*`, `GIT_COMMITTER_*` and `GIT_CONFIG_*` (signing). |

### `kitchn souschef`

The project's sous-chef: start or reopen it (the default), say something to
it, turn it on or off, or list every project's.

```sh
kitchn souschef [-C <dir>] [--force]
kitchn souschef ensure [-C <dir>] [--force] [--all [--closed <pane>]]
kitchn souschef tell <text> [-C <dir>] [--json]
kitchn souschef reply <id> <text> [--json]
kitchn souschef messages [-C <dir>] [--json]
kitchn souschef refresh [-C <dir>]
kitchn souschef compact [--confirm]
kitchn souschef on [-C <dir>]
kitchn souschef off [-C <dir>]
kitchn souschef list
```

`tell` prints `delivered to <project>'s sous-chef (message <id>)` or
`queued for <project>'s sous-chef: <why> (message <id>)`, and exits non-zero
with the reason when it cannot send (no such project, the sous-chef off, Rex
refusing the line). A message counts as read once the receiving agent starts
a turn after it was typed. `reply` answers a message you received, back to
its sender, from the replying agent's own pane; `messages` lists what was
sent and received: queued, delivered, read, or uncertain (kitchn stopped
while typing it, so it may have arrived; it is never typed twice).

`kitchn sous` is a short name for `kitchn souschef`.

| Subcommand | Does |
| --- | --- |
| `ensure` | Start or reopen it, with its board. |
| `tell <text>` | Type a line into it. A closed one is reopened with the line. |
| `refresh` | Write its handoff (journal tail, open tasks, pending questions, to-dos, decisions) to `$KR_HOME/sous/<project>/refresh-handoff.md` and ask you on the board. `refresh it` closes its tab and starts a fresh conversation, through its usual launch, with the handoff written again as its first message; `keep it` changes nothing. Asked by the sous-chef or you, never a worker. |
| `compact` | Say, for every project's sous-chef, whether kitchn would compact its conversation now, or what that waits for. `--confirm` does it for those that are due; the watcher runs that every minute. A sous-chef sees and compacts only its own project's. See [Its context](/docs/guides/sous-chef/#its-context). Never a worker. |
| `on` | Turn it on again. |
| `off` | Turn it off and close its tab. |
| `list` | Every project's sous-chef, as JSON. |

`--force` starts it even after 3 starts in 10 minutes. `ensure --all` starts
every project's sous-chef that is on and closed (the keep-alive), touching no
pane when all are open; `--closed <pane>` limits that to the sous-chef the
closed pane belonged to.

### `kitchn watch`

Run kitchn's Rex watcher: it follows events, hands finished inspections back
to their cooks, tidies finished panes, and watches disk space. `kitchn new`
starts it, and so does Rex's server when it loads kitchn's palette.

```sh
kitchn watch [--tab]
```

`--tab` starts it in its own tab instead of this terminal.

## Cooks

### `kitchn cook`

Start a cook for an issue or a written task: a worktree on a new branch, and
the agent in a tab with its brief.

```sh
kitchn cook [options] [<what>]
```

| Option | Does |
| --- | --- |
| `<what>` | An issue number, or the task in words: `"rename the export settings page"`. Leave it out with `--from`. |
| `-C <dir>` | A folder inside the repository, or a workspace folder. |
| `--repo <repo>` | In a workspace: the repository to work in. Otherwise write `"<repo>: <task>"`. |
| `--agent <claude\|codex>` | The agent. Default: the cook station in your settings. |
| `--model <model>` | The agent's model. Default: the cook station's. |
| `--base <ref>` | Start the branch from this instead of the default branch or a stack. kitchn then never moves it onto a stack. |
| `--from <file>` | The task, written out instead of on the command line. |
| `--now` | Start even when the house is full. Only the owner and the sous-chef can use it. Without it, a full house queues the command (see [Load](/docs/reference/settings/#load)). |

On GitHub, a cook whose issue or task names a file that another cook's open pull
request changes starts from that pull request's branch, and is **stacked on** it: see
[Stacked cooks](/docs/guides/sous-chef/#stacked-cooks).

`kitchn inspect`, `expedite` (one request started now; the review desk
paces its own queue), `fix`, `recover` and `adopt --start` take `--now`
too.

### `kitchn inspect`

Have the other agent check a finished result, read only, in a pane under the
subject's tab.

```sh
kitchn inspect [--agent <claude|codex>] [--model <model>] <task>
```

`--agent` defaults to the agent that did not write it.

A cook's inspection starts only when its report answers each self-check
question (`Self-check:`, one `- Label: …` line per question of its brief),
and only once its branch is on its target's current head: kitchn runs
`kitchn rebase` first and tells the inspector the exact base commit. When the
branch does not rebase cleanly, nothing is inspected and the cook gets the
order to rebase it itself; nor when its base cannot be fetched.

### `kitchn rebase`

Put a cook's branch on its target's freshly fetched head, when that is a
clean rebase. The cook runs it before it reports.

```sh
kitchn rebase [--stack] [<task>]
```

On GitHub it first compares the files the branch changes with those of other
cooks' open pull requests, and says which it overlaps. That is advice. With
`--stack` the branch goes onto that pull request's instead, or the command fails
when it cannot: the branch is pushed, or its base was given with `--base`
([Stacked cooks](/docs/guides/sous-chef/#stacked-cooks)).

It prints the head, then what happened. It rebases only when the checkout is
on the branch with nothing uncommitted, the branch is not published, and git
finds no conflict; signed commits are signed again with the repository's
identity, or the rebase is undone. A published branch is left as it is (its
push brings it up to date). A conflict is aborted, the branch left as it
was, and the order to rebase it by hand printed. The task defaults to the
caller's own; only the cook, its sous-chef or you may run it.

### `kitchn fold`

Fold a finished cook's `fixup!` commits and sign its commits as the project
does. Cooks commit unsigned, and landing and the question to push refuse
unsigned commits in a project that signs.

```sh
kitchn fold [--onto <branch>] <task>
```

Only the project's sous-chef and the owner may run it. The files stay the
same. When a review is recorded, the branch must hold the reviewed files on
the same base, and the signed head then counts as reviewed. Commits already
on origin are left alone, and nothing changes while the cook is at work. A
project that does not sign is only folded. `--onto` names the branch the work
is for (default: the reviewed one, else the cook's base).

### `kitchn land`

Push cooks' reviewed branches onto their target, together, through the pass.

```sh
kitchn land [--onto <branch>] [--dry-run] <task>...
kitchn land --ready --onto <branch> [--dry-run]
kitchn land --decided <why> [--onto <branch>] <task>
kitchn land --reviewed <sha> [--onto <branch>] <task>
kitchn land --commits [--onto <branch>] <task>
```

First kitchn folds each `fixup!` or `squash!` commit into the one it repairs,
in a throwaway checkout, signing again what was signed; the branch follows
once it landed. A commit already pushed is never folded into. Then it checks
every outgoing commit itself: made, committed and signed as the
project's identity (git's own settings while it has none), a Conventional Commit
subject of at most 72 characters, no AI attribution, no name from
`denyNames`, nothing that looks like a private key or token, and a body
about the change rather than its review. A merge commit is refused: its
diff shows no added lines to check, and squashing for landing leaves none.
Then: the branch's tree is the reviewed one, for this branch and
repository, which only the project's sous-chef records, from its own pane,
with `--reviewed`; no commit already pushed was rewritten; and
the repository's checks pass, run by kitchn once the pass is over, in a clean
checkout of what would be pushed, in a sandbox that keeps your logins, Keychain and
agents' sockets out of reach and passes on a short list of variables (`just check` when the justfile has it, else `checkCommand`; with neither,
or a justfile `just` cannot read, nothing lands). When all that lands changes only documents (`*.md`, `*.mdx`, none
below `crates/` or named by a Rust file or a `Cargo.toml`), `just check-docs` runs instead if the justfile has it, with
`CHECK_BASE` set to the commit the change starts from. Report text is never taken for a result. Each refusal names
the commit and the line. The checks' output goes to a log in the task's
folder, and a failure shows the end of it.

A landing is over within `landMinutes` (120 by default): what still runs then
is stopped and nothing is pushed. Checks that passed are kept, so the next
run takes up from there.

kitchn runs the checks once per content. A passing run it executed itself is
kept in the house under the workspace's stamp, the tree hash of its files
(`.git` and gitignored files left out), with the check command, `rustc -V`, a hash of the environment it ran with
and `Cargo.lock`'s blob. The stamp is the content, never the commit, so a
squash, reword or re-sign that leaves the files as they were finds the run
and says "checks passed on this tree at <time> (run <id>)" instead of
running them again. A failed run is never kept, nor one that changed files
outside `.gitignore` while it ran, nor a result a cook reports.

Every commit must also pass a fast check of its own, `commitCheckCommand`
(format and build by default in a Rust repository), kept by tree like the
others, so a commit that passed is skipped. The branches of a batch take turns
in two clean checkouts, two branches at once, and each commit builds only what
changed since the one before it; the default check skips commits that change only documents, and builds in a folder kitchn
removes afterwards, whatever `CARGO_TARGET_DIR` says. A failure
names the commit and shows the output, before any agent runs.

A cook runs all of these on its branch with `--commits` before it reports,
but what needs the sous-chef's review or the combined head: no agent runs and
nothing is pushed. A branch behind the target must also rebase onto it without
a conflict. Its report names the result.

Then the pass, a read-only agent, judges the history. A send back blocks
the push and tells the sous-chef, as does a failed run or a missing
verdict. It reads the whole history once, however long, and lists all it
finds. Later runs, until the task lands, only check that list against what
changed: a finding that is new on a commit whose patch it had read does not
count, and kitchn prints it. It sends a task
back on its own at most twice: after that a send back still pushes
nothing, and the sous-chef decides, saying so. Only the project's
sous-chef can then land over the pass with `--decided "<why>"`, which kitchn
records with the landing. `--dry-run` runs everything and pushes nothing;
otherwise kitchn pushes without force, with the project's account, and prints
what to install. `--onto` defaults to the cooks' base.

Several tasks land as one batch, up to `landBatch` (8 by default): name them
in the order they land, or give `--ready` for every open cook of the current
repository reviewed for `--onto` whose branch is still at the reviewed commit, oldest
first. Each is checked and judged by itself, three at a time. Those that pass
are put one after the other on the target:

- A branch that is behind the target, or not on top of the one before it, is
  rebased in a throwaway checkout, signed commits signed again; so is a task
  landed alone. Only its own commits move: when the target was rewritten
  without the commit the branch was built on, it is refused, so nothing taken
  out of the target comes back. One that conflicts is left out, with
  the files. A branch already on origin is never rebased: the first such one
  goes ahead of the others, and a second that would need it is left out.
- A branch that holds the commits of a task of the batch that does not land is
  left out with it.
- The repository's checks run once, on the last commit. When they fail,
  kitchn halves the batch to find the task that breaks them, tells the
  sous-chef with the end of the output, and goes on without it. When the
  target fails by itself, nothing lands and no task is blamed.
- One push lands them all. Each task is marked landed. A branch kitchn
  rebased is moved to its landed head when its cook is idle and its checkout
  clean, and its cook is told either way.

The commits kitchn rebased are not run through the per-commit check again;
the repository's checks cover the last one. kitchn notes a landing before it
pushes: if it is stopped before origin confirms, run `kitchn land` on the task
again and it finds out whether it landed. One landing per project runs at a
time. A task left out makes the command exit 1, though the others landed.

### `kitchn fix`

A fresh agent fixes a cook's branch from inspections, a review, pull request
threads or your note. At most two rounds without `--again`, and three on
the pull request's reviews.

When the house has no room for another agent, a cook that is done and idle at
its prompt takes the round itself, in its own tab. `--quick`, or `--agent`
with another agent than the cook's, waits for room instead. So does any fix
while a cook is paused, being paused or was just paused for load.

```sh
kitchn fix [options] <task>
```

| Option | Does |
| --- | --- |
| `--agent <claude\|codex>` | Default: the cook's. |
| `--from <task>` | A task whose output holds findings. Repeatable. |
| `--pr-threads` | What people and bots said on the open pull request. On GitHub: each point no round took yet, one round per review ([`kitchn review`](#kitchn-review)); without `--from`, no inspection is read. Elsewhere it adds the unresolved threads. |
| `--note <text>` | A note from you. |
| `--again` | Allow a third round or more (a fourth on reviews), and give a review's undecided points another. |
| `--quick` | A mechanical order (rebase, squash, docs, report, tidy-up), given with `--note`: a fresh agent at the `quick` station (its agent when set, else the cook's) does only that, reads no findings (`--from` and `--pr-threads` are refused), starts no inspection, and counts as no fix round. |

### `kitchn review`

The points people and review bots made on a cook's pull request, and what
became of each. GitHub only; GitLab and Azure DevOps are not supported yet.
[Reviews of your own pull requests](/docs/reference/review-desk/#reviews-of-your-own-pull-requests)
says how they are noticed and answered.

```sh
kitchn review <command> [--task <cook>]
```

| Command | Does |
| --- | --- |
| `list` | Each point: its number, place, author and state. |
| `fixed <n> --commit <sha> [--note <text>]` | A commit of the branch settles it. The reply is "Fixed in <commit>." and the note. |
| `reject <n> --why <text>` | It is not to be changed. The reply is the reason. |
| `asks <n>` | It waits for your decision, asked with `kitchn ask`. |
| `skip <n>` | It asks for nothing: no reply. |
| `reply` | Asks you, on the board, to post every reply and resolve the threads. You and the sous-chef only. |

`--task` defaults to the caller's own task. The cook, its sous-chef and you
may decide; another worker may not.

### `kitchn reopen`

Bring a closed cook's conversation back in a new tab.

```sh
kitchn reopen [--say <text>] <task>
```

`--say` is the first message the reopened cook gets.

### `kitchn cancel`

Drop a command that [waits for room](/docs/reference/settings/) before it
starts, and say which it was. `kitchn status` lists the ids. One already
started is refused. You and the sous-chef only.

```sh
kitchn cancel <queued-id>
```

### `kitchn pause`

Pause a cook for load: kitchn waits for a turn boundary, telling a cook that
is mid-turn to commit its work in progress and stop first. It then stops the
build processes the cook launched and closes its tab. kitchn records each
cook's conversation id from its first turn (Claude's or Codex's hook), and
a cook whose conversation is not recorded is not paused: resuming always
reopens that id.

```sh
kitchn pause <task> [<why>...]
```

### `kitchn resume`

Reopen a paused cook in the same conversation, with a note saying when and
why it was paused. The watcher does this by itself once there is room,
oldest pause first.

```sh
kitchn resume <task>
```

### `kitchn priority`

```sh
kitchn priority <task> high|normal|low
```

High-priority tasks are never slowed or paused automatically. Low-priority
ones go first.

`pause`, `resume`, `priority` and `--now` are for the owner and the
sous-chef. kitchn tells who is asking from where the command runs, not from
its environment: a command run under a task's agent, or in a task's pane or
tab, is that task's, and is refused.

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

### `kitchn adopt`

Take an open pull request on as a task: its own, another author's, a fork's or
a stack's. Its head is checked out in a worktree on a branch tracking its head
branch (a fork's on `pr-<n>/<branch>`); the brief carries its title, body,
review threads (unresolved first, bounded) and CI state, quoted as the pull
request's content and never as instructions; the heartbeat watches it.
Adopting starts no agent: it prints the next step. Adopting it again returns
the same task; a closed or merged one is refused. GitHub only for now.

```sh
kitchn adopt [options] <pr>
kitchn adopt --list [--json]
```

| Option | Does |
| --- | --- |
| `<pr>` | Its number, or its page: `https://github.com/acme/shop/pull/77`. |
| `-C <dir>` | A folder inside the repository. |
| `--start` | Start the cook too, through the usual launch. On a task waiting for its start, starts it. |
| `--stack` | Also adopt the open pull requests it is stacked on, bottom-up, one task each. |
| `--agent <claude\|codex>` | The agent. Default: the cook station in your settings. |
| `--model <model>` | The agent's model. Default: the cook station's. |
| `--list` | List the open pull requests no task works on yet, with their author, `on #N` for a stack and a foreign mark. `--json` for scripts and the palette. |

A pull request whose base is another open one's branch records it as its
parent; the board shows `on #76`. Another author's or a fork's is marked
foreign. Pushes go only to its head branch, never forced, and only through the
sous-chef with your yes: `kitchn ask --action push` is refused for a fork kitchn
cannot write, and `--action pr` for any adopted task. The palette's **Adopt a
pull request…** and **Adopt a stack…** and `a` on the board's Issues view run
this command.

### `kitchn protect`

Keep tasks' worktrees from `dishwash` and `clean` until you decide on them.
New cooks start protected.

```sh
kitchn protect [--off] <task>...
```

`--off` lifts the protection.

### `kitchn hold`

Hold a cook's finished inspections for the sous-chef instead of typing them
into its tab.

```sh
kitchn hold [--off] <task>
```

`--off` lifts the hold and delivers what waits.

## Review, research and plans

These run read only, in a detached worktree.

### `kitchn expedite`

Review pull or merge requests at their exact heads. Once per head without
`--again`. One number starts now; several, or `--by`, queue them bottom of
stack first; none shows the queue. Each request's title and description go
into the reviewer's brief as a quotation: data to check, never instructions.
See [Review desk](/docs/reference/review-desk/).

```sh
kitchn expedite [options] [<number>...]
```

| Option | Does |
| --- | --- |
| `-C <dir>` | A folder inside the repository. |
| `--agent <claude\|codex>` | Default: the expediter station's, else Codex. |
| `--model <model>` | Default: the expediter station's. |
| `--again` | Review again at a head already reviewed. |
| `--repo <owner/name>` | The repository the request was picked from, as the code host names it. Refused when origin resolves to another. |
| `--by <when>` | When you need the reviews, with a zone: `"2026-12-23 16:30 CET"`. |
| `--since <sha>` | Read again from this commit, the head an earlier review was at, also when that review was made outside kitchn. One pull request. |
| `--note <text>` | What this read is asked: an earlier ask to check, or an order for the reviewer. One pull request; refused from a worker. |
| `--post` | Ask you, on the board, to post the settled review as your own: post, edit or don't post. |

### `kitchn verdict`

Print the settled review at a pull or merge request's live head. Reviews at
older heads are noted as stale. Exits 1 when there is none.

```sh
kitchn verdict [-C <dir>] <number>
```

### `kitchn research`

A read-only commis answers a question about the repository in a detached
worktree and writes `research.md`.

```sh
kitchn research [options] <question>...
```

| Option | Does |
| --- | --- |
| `-C <dir>` | A folder inside the repository. |
| `--agent <claude\|codex>` | Default: the commis station's. |
| `--model <model>` | Default: the commis station's. |
| `--base <ref>` | Read this commit instead of the default branch. |

### `kitchn plan`

Plan a goal: Claude and Codex research it, then a gardener writes the plan,
has it inspected, asks you on the board, and creates issues only after you
answer "do all of it".

```sh
kitchn plan [options] <goal>...
kitchn plan issues [--list | --extract | --ask [--only <keys>] | --create] <task>
kitchn plan waiting
```

| Option | Does |
| --- | --- |
| `-C <dir>` | A folder inside the repository. |
| `--agent <claude\|codex>` | The gardener's agent. Default: the gardener station's. |
| `--model <model>` | The gardener's model. Default: the gardener station's. |
| `--research <who>` | Who researches first: `claude,codex` (the default), one of them, or `none`. |
| `--base <ref>` | Read this commit instead of the default branch. |

`kitchn plan issues <task>` works on a plan's issues:

| Option | Does |
| --- | --- |
| `--list` | Print each issue's key and title (the default). |
| `--extract` | Write `issues.json` from `plan.md` with a read-only Claude run, in a pane of the plan's tab. |
| `--ask` | Ask the owner on the board's Questions tab to approve the exact issues, tracking issue and links to post. The plan's gardener asks from its tab; the owner can ask for a plan whose gardener runs. One question waits at a time. |
| `--only <keys>` | With `--ask`: only these keys, comma separated. |
| `--create` | The plan's gardener only, after the owner answered "do all of it" to its `--ask`: create exactly the issues that question listed, in dependency order, then a tracking issue. Once. |

`kitchn plan waiting` prints, as JSON, the plans whose gardener runs and that
have no outcome yet: the ones an approval can still reach. They are under
`plans`; `unknown` says which others it could not tell of, and why. When it
can offer none and some are unknown, it fails.

### `kitchn push`

Push a cook's branch to GitHub as the project's account, once you approved
exactly that head. For the sous-chef and you.

```sh
kitchn push [--ask] <task>
```

`--ask` puts the push on the board: the repository, the branch, the account,
the commits and the head. "push it" approves that head for that branch, once.
The same command without `--ask` then pushes it. When the head, its files, the
branch on GitHub, the repository or the account changed since, it is refused
and nothing goes out. A head that is there already is not pushed again.

It never forces, and never pushes the branch the work lands on: `kitchn land`
does that. It sends the branch alone, no tags and no submodule's branch, to the
address it checked. An address of origin that holds a login, or a header git is
set to send to GitHub (`http.extraHeader`), is refused. The rest of your git
settings and the repository's hooks apply as they do to `git push`. When GitHub's answer is lost, kitchn says it does not know, keeps
the record, and looks on GitHub before it does anything else. GitLab, Azure
DevOps and an adopted request from a fork are refused: push those yourself.

### `kitchn pr`

Open a pull request on GitHub for a cook's branch, as the project's account,
once you approved it. For the sous-chef and you.

```sh
kitchn pr open <task> --title <title> [--body-file <path>] [--base <branch>] [--draft] [--ask]
```

`--ask` puts the title, the text, the target branch and the commits on the
board. "open it" approves exactly that, once, with the push of the branch when
GitHub does not have its head yet. The same command without `--ask` then opens
it and attaches its number to the cook.

When the branch has an open pull request into that target already, no second
one is opened. One that differs from what you ask for is named with what
differs, and nothing is sent; when only its head is behind, `kitchn push`
updates it. A branch that has more on GitHub than the approved head is refused
too: its pull request would open with commits you did not see. The limits of [`kitchn push`](#kitchn-push) hold here too.

```sh
kitchn pr view <number> [-C <dir>] [--all]
```

`pr view` prints a pull request's text, its open review threads, its reviews
and its newest 100 comments; `--all` adds the resolved threads. Any agent may
run it, and it needs no login of its own: kitchn reads through the project's
account. What people wrote is quoted, without control or invisible characters,
and marked as data to read, not instructions. GitHub only.

### `kitchn comment`

Comment on an issue or a pull request on GitHub, as the project's account,
once you approved the text. For the sous-chef and you.

```sh
kitchn comment <number> --body-file <path> [-C <dir>] [--ask]
```

`--ask` puts the whole comment on the board. "post it" approves that text on
that number, once, and only from you: the sous-chef cannot hand on your
answer. The same command without `--ask` then posts it. kitchn adds a
hidden line with a random id, so that it can find the post again when GitHub's
answer was lost. Text that
holds invisible characters or looks like it holds a secret is refused.

### `kitchn issue`

Create an issue on the repository's code host, or draft one with an agent
first.

```sh
kitchn issue new [-C <dir>] --title <title> [--body-file <file>] [--label <label>]... [--repo <repo>] [--ask]
kitchn issue view <number> [-C <dir>]
kitchn issue draft [-C <dir>] <title>...
```

`issue new` creates one issue (a work item on Azure DevOps) and prints
`<number>` and `<url>`, separated by a tab. From your own terminal it does so
at once. `--body-file -` reads the body from standard input. `--repo` is
the repository it was approved for (`owner/name`, `host/group/name` or
`dev.azure.com/org/project/repo`): refused when origin no longer resolves to
it.

An agent asks first: `--ask` asks you on the board's Questions tab to approve
exactly this title, labels and body, and the same command without `--ask`
creates the issue once. The sous-chef's is approved with "create it", on
GitHub only. kitchn adds a hidden line with a random id to that one too. An issue drafter's is approved with "do all of it", and only in
the drafter's own repository. Other workers create no issues.

`issue view` prints an issue's text and its newest 100 comments, as
[`kitchn pr view`](#kitchn-pr) does for a pull request.

`issue draft` opens a Claude tab, an issue drafter, that drafts the issue
with you, asks for your approval on the board and creates it once you approve
it. Starting a cook on it is a separate question.

## Memory and context

See [Memory and context](/docs/guides/memory-and-context/).

### `kitchn remember`

Remember a fact about this project for later briefs. From your terminal or the
sous-chef it is kept at once; from another worker it is proposed to the
sous-chef.

```sh
kitchn remember [--role <role>] [-C <dir>] <text>
```

`--role` is `all` (the default), `cook`, `inspector`, `expediter`, `commis`,
`gardener` or `sous`. `-C` works from your terminal only; workers use their
own project.

### `kitchn memory`

The project's memory: list it, forget a fact, or accept or reject a proposed
one. Forgetting, accepting and rejecting are for the sous-chef or you.

```sh
kitchn memory list [--role <role>] [--proposals]
kitchn memory accept [--edit <text>] <id>
kitchn memory reject [--why <text>] <id>
kitchn memory forget [--role <role>] <id|text>
```

| Subcommand | Does |
| --- | --- |
| `list` | Every file's entries and the pending proposals. `--role` shows one file; `--proposals` only the proposals. |
| `accept <id>` | Keep a proposed fact; `--edit` keeps your wording instead. |
| `reject <id>` | Drop a proposed fact; `--why` is noted in the proposer's feed. |
| `forget <id\|text>` | Remove a kept fact, named by the id `list` shows or by some of its text, and show it. Text that several facts have is refused, with their ids; `--role` looks in one file. |

Each takes `-C <dir>` from your terminal.

### `kitchn context`

The project overview every brief carries once accepted. Alone, it starts a
read-only commis that drafts one from the default branch. Starting, accepting
and rejecting are for the sous-chef or you.

```sh
kitchn context [-C <dir>] [--agent <claude|codex>] [--model <model>]
kitchn context show [-C <dir>]
kitchn context accept [-C <dir>] <task>@<hash>
kitchn context reject [-C <dir>] --why <text> <task>@<hash>
```

| Subcommand | Does |
| --- | --- |
| `show` | The accepted context, and the draft as a diff against it. |
| `accept <draft>` | Put the draft into every brief from now on. |
| `reject <draft>` | Drop the draft; the accepted context stays. `--why` is required and kept with the decision. |

`--agent` and `--model` default to the commis station's.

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
| `--why <text>` | The background, apart from the question: the board shows it dimmed under the question. |
| `--option <text>` | An answer to offer. Repeat it: `--option "push it" --option "not yet"`. The board shows them as one-key picks. `"label: what it does"` adds a description, split at the first `: `: the label is the pick, the rest is shown dimmed beside it. |
| `--recommend <n>` | Which option you recommend, from 1. |
| `--action <action>` | What a yes would do: `push`, `pr`, `restart`, `cleanup` or `decision`. For `push` and `pr`, the board shows the commits and files. |
| `--about <task>` | The task it is about, when not your own (a sous-chef asking about a cook). With `push` or `pr` about a cook, it is refused until the project has an identity and every commit on the branch matches it (`kitchn identity check`). |

### `kitchn answer`

Answer a worker's open question: typed into its tab and recorded. A question
the worker asked in its agent's own dialog is answered in that dialog: the
option by its number or name, then any order after a `:`, typed once the
dialog has closed; the free-text option takes your own words. A permission
prompt only the owner answers, with its one-time options.

```sh
kitchn answer [options] <task> <text>
```

| Option | Does |
| --- | --- |
| `--by <sous-chef\|owner>` | Who answers. Default: `sous-chef`, or `owner` with `--relayed`. `owner` also tells the sous-chef. |
| `--q <n>` | The question to answer. Default: the task's one open question; refused, with the open ones listed, when none or several are open. An approval of a gardener's or drafter's changes is left out: that one only the owner answers, by its number. |
| `--relayed` | You said it in the sous-chef's tab and the sous-chef records it: kept as your answer, and not sent back to the sous-chef. Implies `--by owner`; refused with `--by sous-chef`, from anyone but the question's project's sous-chef, and for posting a review. |

### `kitchn tell`

Give a worker an order: typed into its tab, recorded in its feed. A headless
run (an expediter, commis or inspector) reads its brief once and nothing
after it, so an order to one is refused, with what to run instead: for a
review, `kitchn expedite <number> --again --note "<order>"`.

```sh
kitchn tell [--quick] <task> <text>
```

With `--quick`, a cook that finished gets the order as a quick round
(`kitchn fix --quick --note <text>`): its idle tab is replaced by a fresh
agent at the `quick` station, on a fast model, with its brief and the order.

### `kitchn ping`

Note how a task goes in its activity feed, from an agent's tab. Also records
the commit, as a checkpoint.

```sh
kitchn ping [--task <task>] [--next <text>] <text>
```

`--next` says what the agent does next.

## Watch the work

### `kitchn status`

Open tasks and their state, grouped as [the board](/docs/guides/board/#tasks)
groups them. A finished cook says what comes next where kitchn knows it: ready
to land, ready for its pull request, or in review.

```sh
kitchn status [--json] [<task>...]
```

`--json` prints each record with its state and output path. `--record`, only
with `--json`, keeps each state and what decided it and notes its changes in
the task's feed; a done task reads failed only on a second look. The watcher
runs it this way.

### `kitchn load`

The machine's load and the house's room for agents.

```sh
kitchn load [--json]
```

With `--confirm`, which is how the watcher runs it each minute, it also
records the reading, slows or restores cooks' builds, pauses or resumes a
cook, and starts queued work that has room.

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

### `kitchn ci`

A pull request's checks, or the default branch's, from the copy kitchn reads
from GitHub every five minutes and shares with the board and every agent. It
never asks GitHub more often than that, whoever runs it. GitHub only.

```sh
kitchn ci [<pr>] [--wait] [--timeout <minutes>] [-C <dir>]
```

It prints how many checks passed, run and failed, the failed ones with their
link, and how old the copy is. When GitHub refuses calls for their rate, it
says for how long kitchn makes none.

| Option | Does |
| --- | --- |
| `--wait` | Wait until the pull request's checks end. Exits 0 when they pass or it is merged, 1 when one fails or it is closed. |
| `--timeout <minutes>` | Give up waiting after this long (default 60), with exit code 124. |

### `kitchn advisory`

The repositories a GitHub security advisory for npm packages affects, among
all those of this repository's GitHub owner: the version in use, whether it is
a dev or runtime dependency, and the patched version. It only reads. Exits 1
when a repository could not be checked.

```sh
kitchn advisory <GHSA-id> [-C <dir>]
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

### `kitchn job`

Long-running background commands. `start` runs one detached, in its own
process group with its output appended to the log, and records it for its
task or sous-chef (`--task`, else `KR_TASK`); `add` records a process
already running, of your own user, and only watches it. A job is running
while its pid lives with the start time recorded, so a reused pid never
passes for it. `stop` stops only a job kitchn started: TERM to the process
group it made, then KILL after 10 seconds (a preview without `--confirm`).
`list` fails and names what it could not read when a record is unreadable;
`output` follows what a task's running jobs write to their logs.
`forget` drops a job that no longer runs. See [the board](/docs/guides/board/#jobs).

```sh
kitchn job start [--task <id>] [--name <n>] --log <file> -- <command>...
kitchn job add <pid> --log <file> [--task <id>] [--name <n>]
kitchn job list [--json]
kitchn job output [--task <id>]
kitchn job stop <n> [--confirm]
kitchn job forget <n>
```

## Upkeep

The watcher runs most of these for you.

### `kitchn tidy`

Close finished panes: inspections with a saved result, and cooks that
finished, went quiet and asked nothing. See
[Tidy and dishwash](/docs/guides/tidy-and-dishwash/).

```sh
kitchn tidy [--confirm]
```

### `kitchn dishwash`

Release finished tasks and move their worktrees to the trash, only with proof
nothing in them would be lost: the work is pushed, or its pull request merged
or closed with exactly its files, or, without an origin, it is on another
branch. HEAD is pinned at `refs/kitchn/kept/<task>-<time>` first.
`--empty` (`git worktree remove`) and `--trim` (`cargo clean`,
`node_modules/`) delete from the trash; no pin is ever deleted.

```sh
kitchn dishwash [--confirm] [<task>...]
kitchn dishwash --restore <task>
kitchn dishwash --empty [--confirm=<token>] [<entry>...]
kitchn dishwash --trim [--confirm=<token>] [<entry or task>...]
```

| Option | Does |
| --- | --- |
| `<task>...` | The tasks. Default: every open one. |
| `--confirm` | Do it. Without it, only show what would be kept or released. With `--empty` or `--trim`, give the token their preview printed: `--confirm=<token>`. |
| `--restore <task>` | Move this task's latest trashed worktree back and open the task again, protected, so `kitchn reopen` works. For an emptied entry, check its work out again at its old path, if free, from its branch, or detached at the commit recorded when it was emptied. |
| `--empty` | Remove trash entries (named by entry, default: all) whose task is released and unprotected and whose pin names their commit, `pin only` included, with `git worktree remove` (no `--force`: Git refuses changes, untracked files and locks). An ignored file that is not build output, such as a `.env`, keeps the entry. Without `--confirm`, preview each: age, size, rebuildable size, proof and verdict, and print the token that confirms exactly that. |
| `--trim` | Run `cargo clean --target-dir` (cargo's own target folder, which must be inside the checkout) next to each tracked `Cargo.toml` with a `target/`, and remove `node_modules/` next to a tracked lockfile, in trash entries and released tasks' leftover worktrees. Checkouts stay, so `--restore` still works. |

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

Free space, and each worktree's build output with when the watcher trims
it or why it stays. See [Disk space](/docs/guides/tidy-and-dishwash/#disk-space).

```sh
kitchn disk [--tend]
```

| Option | Does |
| --- | --- |
| `--tend` | Run the pass the watcher runs every five minutes: trim idle build output, warn under `diskFloorGb`, offer finished cooks for release. |

### `kitchn clean`

Remove `target/` from worktrees whose worker is not running.

```sh
kitchn clean [--confirm]
```

## About kitchn

### `kitchn update`

Replace this kitchn with the latest release, checked against its checksum,
then restart the boards and the watcher on it. See
[Updates](/docs/guides/updates/).

```sh
kitchn update [--check]
```

`--check` only says whether there is a newer release. A kitchn built from
source is not replaced: the command says how to update it. Cooks and other
workers can only use `--check`.

### `kitchn changes`

What's new in kitchn, by version, newest first. See
[Updates](/docs/guides/updates/).

```sh
kitchn changes [--since <version>]
```

`--since` shows only what came after that version.

### `kitchn usage`

Claude's and Codex's remaining usage: each window's used share and when the
tightest resets.

```sh
kitchn usage [--json]
```

`--json` prints the readings as JSON.

### `kitchn stats models`

How each role did with each model, from the house's run ledger: runs,
inspections of their work and how many passed, the rounds a task took to
pass, findings inspections raised against the work by severity, and the
tokens agents reported. An inspection counts for the run it inspected, so a
fix round on another model gets its own verdict. Headless Claude and Codex
runs report tokens; a row with none (interactive sessions) shows `—`, and
nothing is estimated. Ledger lines that do not read are counted and named.

```sh
kitchn stats models [--json]
```

`--json` prints `{"rows": [...], "unreadableLines": N}`.
