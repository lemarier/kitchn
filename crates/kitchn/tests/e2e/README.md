# End-to-end tests

These tests run the real `kitchn` binary through whole workflows: `kitchn new`,
a cook from start to the trash, questions, memory, tidy's safety rules. Nothing
real takes part: no network, no Rex, no Claude or Codex, no GitHub. Run them
with `just e2e`; `just test` and `just check` run them too. They need
`python3`, `git`, `lsof` and `ps` on `PATH`.

## The kitchen

`harness.rs` builds a `Kitchen` for each test, in its own temporary folder:

- `kr/` is `KR_HOME` and `home/` is `HOME`, so nothing reads or writes the
  owner's `~/.kitchn-rex`, `~/.claude` or `~/.codex`;
- `src/shop` is a git repository with one commit on `main`, pushed to the bare
  `remote/shop.git` as `origin`. `Kitchen::on_github()` names origin
  `git@github.com:acme/shop.git` instead, so kitchn treats it as a GitHub
  repository; git still reaches the bare repository, through a fake `ssh` set
  as `core.sshCommand`;
- `fakes/` holds the fakes, their state and their logs, and is first on `PATH`;
  a fake `df` there reports a 1 TB disk with 500 GB free, so disk pressure
  never follows the machine's own.
- `load` stands in for the machine (`KITCHN_LOAD_FILE`): it reads
  `cores 64 idle`, so the kitchen's agents start whatever machine runs the
  tests, however small or busy. The scenarios about waiting for room change
  it: `Kitchen::set_load` (`load 3`, say) for the load, `Kitchen::set_cores`
  for the number of agents at once.

Every `kitchn` runs with a cleared environment: `PATH`, `HOME`, `KR_HOME`,
git's settings from the kitchen only, and `REX_BLOCK` naming the owner's own
pane. Panes get the same environment plus what kitchn passes with `--env`.

kitchn already reads where its tools are from the environment, so the tests
need no seam of their own: `REX_BIN` points at the fake `rex`, and
`KR_CLAUDE_BIN` and `KR_CODEX_BIN` at the fake agents. `gh` is found on
`PATH`.

Dropping a `Kitchen` makes the fake Rex refuse new panes (a kitchn still running
in the background then opens nothing), stops every pane's process group, then
kills whatever still runs with the kitchen's path in its command line or
environment, the watcher included, and fails the test if something survives.
A test process that is killed drops nothing: the fake watcher and the boards'
stand-ins end by themselves once that process is gone, and a guard
(`fakes/guard.py`), which the first kitchen starts in a session of its own,
kills everything else of its kitchens. It knows them by the tests' pid in their
environment (`E2E_HARNESS_PID`), or as a program or a job of a folder
`e2e-<pid of the tests>-…`; a process that only names the folder is left alone.
The folders themselves stay.

## The fakes

They are Python scripts (`fakes/*.py`), written into the kitchen at the start.
Each program is a link to `run-text`, with its script beside it in
`<name>.text` (`test_exe::write`): macOS checks every new program file at its
first run, one at a time for the whole machine, so fakes that were files of
their own made suites running at once queue behind each other.
`fakes/board.py` is no fake: it runs the real board in a terminal and reads
what its System view draws (`Kitchen::board_shows`).

**`rex`** keeps sessions, tabs and panes in `state.json` and logs each call,
with its exit code, to `calls.jsonl`. It answers the calls kitchn makes:
`new`, `window new`, `split`, `session ls`, `session inspect` (no app shows a
tab, so no pane is owned), `window ls`, `block ls`, `block inspect`,
`block close`, `block call … program_status` and `process`,
`capture`, `send`, `send-key`, `focus` and `do`, and the tests' own
`fake-restore` (`Kitchen::restore_as_shell`), which leaves a pane a bare
login shell as Rex restores one after a restart; a line typed into it runs
as its program, unless a word of it is in `quits` (`Kitchen::quits`). A pane runs its command as a
real detached process: its output is the pane's screen (`panes/<n>/screen`),
and what kitchn types into it is appended to `panes/<n>/input`
(each key's name to `keys`). Enter in a pane whose screen ends in an agent's
prompt runs its prompt hook, as the turn a real agent starts
(`Kitchen::no_turns` stops that). A pane's
program status comes from the OSC 7501 records on its screen, as in Rex. A
missing pane exits 3, like Rex. A pane belongs to the server it was opened on
(`-S`, else `REX_SERVER`, else the default one), and is missing on any other
(`Kitchen::kitchn_on`); `Kitchen::stop_server` stops one and
`Kitchen::start_servers` brings it back. `process` gives a pane's child while its
command runs, else its last exit code. Calls starting with a line of `refuse`
exit 1 (`Kitchen::refuse`); calls starting with a line of `unanswered` exit 0,
print nothing and do nothing (`Kitchen::unanswer`), so kitchn cannot tell
whether a pane opened; a pane whose command has a word in `norun` (default
`board`, a TUI that needs a terminal) runs a stand-in that, for a board, writes
the record kitchn's board writes. The watcher (`kitchn watch`) runs in no
pane.

**`claude` and `codex`** are one script (`agent.py`). It logs each run (agent,
mode, task, working folder, arguments, brief and the subagent cap in its
environment) to `agents.jsonl` and follows
the first rule in `agents.json` whose `when` text is in its brief and, when
the rule has `args`, whose text is in its arguments. A rule's steps can print
a line, exit with a code (an interactive agent's exit code is what Rex's
`process` then reports), commit a file (under a message
of the rule's own, if it gives one), write `.kr-report.md` naming the head, run `kitchn`
(`ping`, `ask`, `remember`…), optionally as a tool call its hooks log
(`kitchn hook pre` and `post`) or with `KR_TASK` and `REX_BLOCK` cleared
(`cleared.jsonl`, `Kitchen::cleared`), end a turn through the real `kitchn hook stop`
(its answer goes to `stops.jsonl`, `Kitchen::stops`), report its context
through `kitchn statusline`, run the session-start hook that follows a
compaction (its output goes to `compactions.jsonl`), run a subagent of its
own through the subagent hooks (`subagents.jsonl`, `Kitchen::subagents`),
draw a screen over its prompt, ask first whether to trust its folder (a rule's
`"trust"`; the answers go to `trusted.jsonl`), ask how to resume its conversation
(`resumed.jsonl`, `Kitchen::resume_choices`), leave a `sleep` running
in the worktree, report a status, or give a headless run its result; see the
script's header. An
interactive agent then reports idle and waits, as a `sleep` whose name is the
agent's path, since kitchn tells an agent from what it launched by its program's
name. A headless agent (`claude -p`, `codex exec`) prints or writes its result
and exits; with no rule it approves.

**`gh`** serves issues and pull requests from `issues.json` and `pulls.json`
(`Kitchen::gh_issues`), logs every call to `gh-calls.jsonl` and records writes
(create, edit, comment, close, and `api` calls whose method is not GET, given
or implied by fields, but a GraphQL query) in `gh-writes.jsonl`, with the
repository each went to and the JSON of an `--input` file; a posted review
answers with an id and a page, and listing a pull request's reviews shows the
posted ones; a file `gh-refuse` makes writes fail untaken, `gh-lose` makes
them go through with their answer lost; it refuses a write to any repository but
`acme/shop`, and a GraphQL mutation that names none. kitchn's status query
(`query KitchnStatus`) answers from `pulls.json` and, for the default branch,
`default-branch.json` (`{"name", "oid", "checks"}`). A file `gh-limit.json`
(`{"status", "headers", "message"}`) makes GitHub refuse every call for its
rate, or with `"only"` the calls holding that word. What was said on each
pull request is in `reviews.json`: the status query counts it, `query
KitchnReview` reads it, and kitchn's replies change it. It does not evaluate
`--jq`: such a call answers from `answers.json` or fails, as
gh without a network would.
It runs as the login in `GH_CONFIG_DIR` (`Kitchen::sign_in`), or, as gh does,
as the one a token in `GH_TOKEN` and the like names (`for-<login>`).
`on_github()` signs `shop-bot` in for every project; `Kitchen::gh_accounts`
puts others in its place, with what `accounts.json` has `api repos/acme/shop`,
`api user` and `api user/emails` answer each (`"user": false` makes `api user`
fail). Each logged call keeps its login. An agent's `login_shell` step runs a
script in a login shell and logs what it prints (`Kitchen::shells_of`).

## Adding a scenario

1. Add `<scenario>.rs` next to the others and a `mod <scenario>;` line in
   `main.rs`.
2. Build a kitchen with `Kitchen::new()` (or `on_github()`), run
   `k.start()` for `kitchn new`, and say what the agents do with
   `k.agents(json!([...]))` before cooking.
3. Drive kitchn as the owner with `k.kitchn(&[...])`, or as a worker with
   `k.kitchn_as(task, &[...])`; `k.cook("<task>")` returns the task's id, pane
   and worktree once what it started in the background has ended.
4. Assert on what kitchn did: its output, task records (`k.task`), the panes
   (`k.panes`, `Pane::input`), the calls (`k.rex_calls`, `k.gh_calls`), the
   agents' briefs (`k.agent_runs`) and git.
5. Wait for agents and background work with `wait_for`, which polls with a
   timeout; never sleep a fixed time.

The scenarios share the machine with whatever else runs on it. Each kitchen
holds one of four places (`SCENARIOS_AT_ONCE`), so at most four scenarios run
at once whatever `--test-threads` says; and every timeout is `patience()`,
one minute scaled by the load per core and capped at five, read again as a
wait goes on and never lowered within one wait.
A command that runs past it is killed, and the failure names the command, the
load, the processes it still ran and what it had printed.

A scenario that finds a bug fixes it in its own `fix:` commit naming the
scenario.
