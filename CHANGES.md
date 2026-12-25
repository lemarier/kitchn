# What's new in kitchn

One section per version, newest first, in plain words: what a sous-chef or a
cook does differently. kitchn is built with this file and, after an update,
tells each sous-chef the sections it has not seen yet. `kitchn changes` prints
them.

## 0.0.2

- After updating, the owner runs these once, in their own terminal: `kitchn
  setup`, which updates the agents' skill and the Rex palette; `kitchn account
  add github <login>` for each GitHub login they use; then `kitchn account
  check`. A project on GitHub starts nothing until its account is named and
  signed in; the refusal says which command fixes it.
- Then `kitchn setup --rex-resume` and `rex config reload`, also if you ran
  them for 0.0.1: with its rules, Rex no longer brings kitchn's agents back
  after a restart. The new ones keep each agent's account and subagent limit.
- When several GitHub accounts can push to a project, name one with `kitchn
  identity set --account <login>`; `kitchn new` no longer asks on the board.
- Each GitHub account's login is in a private folder of kitchn's. An agent's
  pane keeps its account in a login shell, after a Rex restart and when
  reopened, whatever `GH_TOKEN` Rex's server has, and its pushes to a
  `git@github.com:` remote go over HTTPS as that account, not with your SSH
  key.
- Agents commit unsigned, as the project's identity. `kitchn fold <task>`
  folds a finished cook's fixups and signs its commits, for the sous-chef and
  the owner; a review and an inspection of the same files on the same base
  still count. Asking to push refuses unsigned commits wherever git is set to
  sign.
- `kitchn land` runs a repository's checks in a sandbox: they read none of
  your logins, Keychain or other files of your home but toolchains, reach no
  ssh-agent or Rex, and write only to the checkout, build caches and temporary
  folders. When the sandbox cannot be applied, nothing lands. It does not hide
  what a running program of yours has in its environment: keep logins in
  files.
- Those checks get a short list of variables (`PATH`, `CARGO_HOME`,
  `RUSTFLAGS`…) and not your git or npm settings: one that needs another
  variable sets it itself.
- `kitchn land` refuses reviewed files on another base: they are other changes
  there, so review them again.
- `kitchn update` installs the latest release, checked against its checksum;
  `--check` only says whether there is one. A source build says how to update
  it instead. Cooks can only use `--check`.
- After an install, each project's board and the watcher restart on the new
  kitchn by themselves, in a pass that starts within a minute (at once with
  `kitchn update` and `just install`).
- `install.sh` runs only once all of it has arrived, so a download cut short
  installs nothing.
- After a reboot, the watcher starts with Rex's server and the boards come
  back by themselves. A cook or inspection whose pane came back as a plain
  shell shows as failed, not working, and holds no seat; `kitchn recover` and
  `kitchn reopen` close that shell and resume the cook. This was not tried
  through a real reboot.
- kitchn no longer takes a live agent for gone when it runs on another Rex
  server, or when its server does not answer: it waits and says why, and
  starts nothing beside it. If the pane is closed for good, the message gives
  the command that says so.
- Running `kitchn new` in a folder means you trust it: the sous-chef and the
  cooks there accept Claude Code's or Codex's folder-trust prompt for it, and
  say so. In any other folder the prompt waits for you. A worker cannot run
  `kitchn new`; a sous-chef's opens the project without trusting its folder.
- kitchn notices reviews and comments from people and review bots on a cook's
  GitHub pull request, tells the sous-chef once, and shows on the board how
  many points are fixed, rejected or ask you. `kitchn fix <task> --pr-threads`
  gives each new review one round, without the inspection; `kitchn review`
  lists the points and records each decision.
- `kitchn review reply` asks you to post the replies and resolve the threads:
  only your own answer on the board sends them. Only your own answer posts an
  expediter's review too: `--relayed post` is refused.
- `kitchn expedite <PR> --since <sha>` starts a second read from that head,
  also when the earlier review was made outside kitchn; `--note "<text>"`
  gives the reviewer the earlier ask, or an order. Its brief carries the pull
  request's live head, checks, reviews, mergeability and open threads, and
  names a read that failed as a gap.
- On GitHub, a cook whose issue or task names a file that an open pull request
  changes starts on that pull request's branch; its brief and the board say
  "stacked on #N". `--base` keeps it off. `kitchn ready` says how to open its
  pull request with `gh stack link`, `kitchn land` refuses it without
  `--onto`, and the sous-chef is told once when the pull request below merges
  or was closed.
- Sharing files with an open pull request is otherwise advice: `kitchn ready`
  and `kitchn rebase` say "overlaps #N; consider stacking", and nothing waits.
  `kitchn rebase --stack` puts an unpushed cook on top of it. Lockfiles,
  `changes/` notes, pull requests idle for 14 days and those no cook of the
  project made don't count. The ready line says when a pull request's file
  list could not be read in full.
- A finished cook no longer shows as working: it sits under Waiting and says
  "ready to land", "ready for its pull request" (when it has one, or its
  target takes only pull requests), or that its inspection or fix round comes
  next. An unsigned branch is ready too, with a word to sign it first.
- The sous-chef hears that a cook is ready when its turn ends, once per head,
  and not while the cook's own `kitchn job` runs: the board and `kitchn
  status` say which job it waits for.
- A cook's tab has a pane on its right that follows its running `kitchn job`s,
  then says how each ended; it closes with the cook. `kitchn job output
  [--task <id>]` does the same in any terminal. A job's end is told to the
  task that started it at once, even while that task is idle.
- The To-do list also holds the sous-chef's own follow-ups: its `kitchn todo
  add` adds one for itself, `--for owner` one for you. Existing to-dos are
  yours. On the To-do tab you tick one (`x`), ask the sous-chef to do it
  (`s`), add one (`a`) or show the done ones (`h`).
- kitchn hands an idle sous-chef the next of its own to-dos, the soonest due
  first, each once, while the house has room for another agent. `kitchn todo
  next` says which is next, or what it waits for.
- kitchn compacts a sous-chef's conversation at a quiet moment once its
  context is 60% full (`compactAtPercent`; 0 turns it off), hands it what
  kitchn's records say after, and says both on the board. `kitchn souschef
  compact` says how full each one is, or what the compaction waits for.
- The handoff of `kitchn souschef refresh` lists the open to-dos, with whose
  each one is, and each task's pull request.
- On GitHub, kitchn reads every pull request's checks, reviews and
  mergeability in one query a project every five minutes, shared by the
  heartbeat, the board and the review desk. `g` on the board reads it again
  when it is over a minute old.
- `kitchn ci` shows the default branch's checks, `kitchn ci <pr>` a pull
  request's, and `kitchn ci --wait <pr>` waits for them, all from that copy.
  Agents use it in place of `gh run watch`. GitHub only.
- When GitHub refuses a call for its rate, every kitchn command stops calling
  as that account until GitHub takes calls again; the board's header says
  "GitHub paused" and its System view why and for how long.
- `kitchn advisory <GHSA-id>` lists the repositories of a GitHub owner that a
  security advisory for npm packages affects, with the version in use, dev or
  runtime, and the patched version. It only reads.
- `kitchn tell` says "told" only once the agent started a turn. While the pane
  shows a dialog or unsent text, it says "queued: …" and types the order once
  the prompt is empty; answers, inspections and messages wait the same way.
  What an agent at work is told is typed as soon as its turn ends.
- A line kitchn typed and did not see sent, in Codex too, is reported as
  "typed, not sent", left in the prompt, and never typed again. The board
  shows which answers wait to be typed, and why.
- `kitchn tell` to a review, research or inspection run is refused, with what
  to run instead: nothing read it.
- A board question starts on its recommended option, so Enter answers it. A
  question to post a review starts with nothing picked: Enter alone never
  posts.
- The board sends an answer without waiting for it: "sending Qn…" shows at
  once, keys keep working, and an answer not sent comes back with its text.
  Quitting the board no longer stops an answer on its way, unless kitchn has
  not yet checked who answers: then the question stays open. A phone's return
  key confirms and sends too.
- An answer takes about a second in a house of hundreds of tasks. Each
  answer's steps, with how long each took, go to `steps.log` in kitchn's home.
- When you answer a question kitchn acts on itself, such as posting a review,
  the sous-chef is told what came of it.
- `kitchn answer --by owner`, `kitchn remember` and the memory decisions check
  the processes and the pane they run in, not only `KR_TASK`: a worker cannot
  pass for you or the sous-chef. A sous-chef whose project name differs from
  its task id (`Demo App`) can decide on memory proposals.
- `kitchn memory forget <id or text>` removes a kept fact that no longer holds
  and shows it (the owner or the sous-chef). `kitchn memory list` starts each
  fact with its id.
- `kitchn config set <key> <value>` sets one setting, such as
  `<project>.reviewGuide`, checked as setup checks it; `kitchn config get`
  prints one. A sous-chef sets only its own project's.
- `kitchn identity infer` picks the account's address that the signing key
  has, says when it is not the usual one, and refuses when none is.
- In a full house, `kitchn fix` gives the round to its cook when that is done
  and idle at its prompt, instead of queueing a fresh agent. `kitchn cancel
  <queued-id>` drops a command that waits for room.
- `kitchn cook --from <file>` reads the file when you run it, also when the
  cook is queued; a missing, unreadable or empty one is refused at once.
- `kitchn fix` keeps the previous report when its `Head:` is a short sha of
  the round's head, or a commit with the same files, and says so.
- `kitchn inspect` starts nothing while an inspection of the same commit runs:
  it names that one, and its result reaches the cook and the sous-chef.
  Another `--agent` or `--model` still starts one.
- A cook paused for load keeps its seat, resumes before any queued work, and
  never reads as failed while its tab closes. Nothing queued starts within
  five minutes of such a pause, except with `--now`.
- A planner that ended its turn, with nothing of its own running, holds no
  seat: `kitchn status` and the board list it as waiting and say what for.
- A task marked done with `kitchn done` stays done when its agent or runner
  reports an error afterwards.
- A change to documents only (`*.md`, `*.mdx`, none below `crates/` or named
  by Rust code) skips the Rust builds and tests; the cook's brief says so.
  `just check-docs` still runs in place of `just check` when the justfile has
  it: in kitchn's own repository, that checks the change notes, the links and,
  when it changed, the website.
- Tasks that land together no longer fail now and then with git's "failed to
  read … commondir".
- `kitchn tidy` closes a finished review's pane once its result is saved,
  unless something still runs or waits there. It keeps a tab whose questions,
  feed, run log or last turn it cannot read, and says why.
- Releasing a cook also releases its finished inspections, so its worktree
  moves to the trash; `kitchn dishwash --confirm` names what uses one that
  stays. When cleanup keeps a cook you released, the board asks what now.
- `kitchn dishwash` releases a cook whose pull request merged or closed with
  exactly its files, as after a squash merge, or was rebased onto a newer main
  before it merged.
- The heartbeat no longer calls a cook idle that started a turn since its last
  one ended or whose questions or run log it cannot read, and no longer
  reports commits its pull request already holds.
- The watchdog no longer reports kitchn's own waits (`kitchn wait`,
  `wait-proc`, `ci --wait`) as long-running; what they wait on still counts.
- Events and notifications name a task without an issue by one short line and
  its task id, never its whole text.
- Commands that act after they print (`answer`, `cook`, `land`, `reopen`,
  `update`, `plan issues --create`, `tidy --confirm` and others) finish their
  work when their reader goes away, as with `| head -1`.
- `kitchn reopen` answers Claude's resume question with the full session, and
  agents start without their update check, so no menu covers a cook's prompt.
- For scripts: `kitchn plan waiting` prints `{"plans": [...], "unknown":
  [...]}`, with the plans it could not read under `unknown`; `kitchn status
  --json` adds `short_name` to an event and `waiting_for` to a waiting
  planner.
- What several kitchn processes write to a task's feed or a log at the same
  moment is all kept, and a file in a sous-chef's outbox that cannot be read
  no longer stops its other lines: `watch.log` names it.

## 0.0.1

The first release: kitchn runs a brigade of coding agents (Claude Code, and
Codex if you have it) in Rex on macOS.

- `kitchn setup` sets up your Mac, then `kitchn new` starts a project: a
  sous-chef you talk to, with a live board beside it.
- `kitchn cook` gives each task one owner: an agent in its own tab, worktree
  and branch.
- Questions come to you on the board, and your answer is typed back to the
  agent that asked.
- `kitchn inspect` has another agent check the exact commit, read only;
  `kitchn fix` repairs what it finds.
- `kitchn land` checks every commit, has an agent read the history, runs the
  repository's checks, then pushes.
- `kitchn expedite` reviews pull requests and posts only on your yes;
  `kitchn adopt` takes one on as a task.
- `kitchn research` and `kitchn plan` explore and plan; issues are created
  only once you approve.
- Works with GitHub, GitLab, Azure DevOps and plain git, as one identity per
  project (`kitchn identity`).
- `kitchn remember` and `kitchn context` carry a project's facts into every
  brief.
- Agents share the machine: when it is full, new ones wait and builds slow
  down. `kitchn usage` shows what is left of your plans.
- A failed run says why, and is retried once or brought to you. After Rex
  restarts, the board and the watcher come back.
- `kitchn dishwash` moves finished worktrees to a trash you can restore from,
  only with proof that no work is lost.
- kitchn's logs and records hold no secrets, and only you can read them.
- After an update, each sous-chef is told once what changed; `kitchn changes`
  prints it.
