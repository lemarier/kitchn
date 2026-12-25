# Logs and records

What kitchn writes that holds free text, who can read it and how long it
stays. The owner's rule: nothing kitchn writes may leak a secret.

## The rules

- **One filter.** `kitchn_core::redact` takes out the userinfo, query string
  and fragment of every URL; tokens by their prefix (GitHub `ghp_`, `gho_`,
  `ghu_`, `ghs_`, `ghr_`, `github_pat_`, GitLab `glpat-`, Slack `xoxb-` and
  `xoxp-`, Anthropic and OpenAI `sk-…`, AWS `AKIA…`/`ASIA…`); `Bearer`
  tokens and `Authorization:` values; private key blocks; the value of any
  `key=value`, `key: value` or `--key value` whose key names a token,
  secret, password, API, access or private key, authorization, credential
  or cookie; and runs of 40 or more letters and digits that mix upper case,
  lower case and digits (commit hashes and paths stay). A quoted value ends
  at its unescaped closing quote, also when it is quoted inside a JSON
  string (`\"…\"`), so `{"password":"abc\"def"}` loses all of `abc\"def`;
  a replaced run never splits an escape, so JSON stays valid. Token counts
  (`input_tokens`) stay. Every writer below marked *redacted* passes its
  text through it before any cut, since a cut could leave too little of a
  token to recognise, and a tail read from inside a file drops its cut first
  line for the same reason. Scripts use the same filter through
  `kitchn redact` (stdin to stdout).
- **Owner only.** Files kitchn creates are 0600 and folders 0700
  (`kitchn_core::private`). A file that already exists keeps its mode, so
  settings and repository files outside the home are never changed. When
  the board or the watcher starts, kitchn brings the rest of its home to
  those modes, keeping a file's owner-execute bit; every other command
  checks only the home's top folder. It changes only its own entries: never
  a link, a socket, a file of another user, or anything inside `worktrees/`
  or `trash/` (Git worktrees and what dishwash set aside).
- **Agent output is the agent's.** kitchn does not rewrite what an agent
  writes itself (`agent.log`'s stderr, `.kr-report.md`, a plan, the
  sous-chef's journal, Codex's `-o` output, a job's log). What kitchn shows or
  passes on from it (a last line, a cause, a step) is redacted.
- **No command lines of agent launches.** The brief is an agent's last
  argument and may hold anything the owner wrote; kitchn passes it to Rex
  and writes no log of it. `stops.log` keeps the program, not its command
  line. No environment is written anywhere.
- **Briefs are inputs, not logs.** `brief.md` and fix briefs carry the
  owner's task text to the agent unfiltered, owner only.

## Inventory

Paths are under kitchn's home (`KR_HOME`, `~/.kitchn-rex` by default) unless
they start with a worktree. "Forever" means no code removes it: task folders
are never deleted.

| File | What goes in | Filter | Kept |
|---|---|---|---|
| `palette.log` | each palette action's kitchn call and its output; why a pick gave up | redacted (`kitchn redact`, umask 077) | forever |
| `watch.log`, `watch.log.1` | the watcher's events (`kitchn watch-log`), one line each, and, for a watcher started in the background, its start and each line `rex do` prints (in pieces of at most 4 KiB); the board's System view shows the last ones | redacted | moved to `.1` past 1 MiB, one kept |
| `stops.log` | time, task, pid, run time, program | program only | forever |
| `tasks/<id>/activity.jsonl` | pings, events, guard notes, the agent's last message (heartbeat) | redacted on write and on read | forever; 600 characters an entry |
| `runs.jsonl` | the run ledger: role, agent, model, usage, verdict, a failure's cause line | redacted | forever |
| `tasks/<id>/runs.jsonl` | every command the agent runs (hook), its description and words, the id of the subagent that ran it, and each subagent's start and end (its kind and transcript path), and each start of the agent's process | redacted | forever; command cut to 2000 characters |
| `tasks/<id>/turns.jsonl` | when each turn started and ended (prompt and stop hooks), for `kitchn stats time` | times only | forever; stops growing at 1 MiB |
| `tasks/<id>/waiting.json` | the pid `kitchn wait-proc` waits on, its own pid and its deadline | numbers only | removed when the wait ends |
| `tasks/<id>/waited.at` | when the task's last `kitchn wait-proc` ended | a time only | replaced each wait |
| `waits/<pid>.json` | a running `kitchn wait`, `wait-proc` or `ci --wait`: its pid and start, so the watchdog leaves it alone | numbers only | removed when the wait ends, or by the next sweep |
| `tasks/<id>/turn.json` | the agent's last message | redacted | replaced each turn; last 4000 characters |
| `tasks/<id>/questions.jsonl` | questions, options, answers | redacted | forever |
| `tasks/<id>/answers.jsonl` | how each answer given as the owner's came in: board, command or relayed, from which pane | redacted | forever |
| `messages/<id>.json` | messages between owner, sous-chefs and tasks | redacted | 30 days once settled |
| `tasks/<id>/orders.json` | lines waiting to be typed into a worker's pane (orders, answers, notices) | redacted | until typed |
| `lines/<task>.lock` | empty: held by the kitchn giving a task lines or closing its pane | none needed | forever |
| `panes/<pane>/keep.lock`, `entered` | the pid of the kitchn typing into a pane; when a line was last entered there | a number and a time | forever |
| `sous/<name>/outbox/<key>.json` | lines waiting to be typed into a sous-chef's pane (alerts, notices, messages) | redacted | until delivered |
| `sous/<name>/delivered/`, `delivering/` | timestamps | none needed | 30 days |
| `sous/<name>/brief.md` | the sous-chef's brief | none (input) | replaced on each start |
| `sous/<name>/journal.md` | the sous-chef's notes | agent's own | forever |
| `tasks/<id>/agent.log` | a headless agent's stderr, then kitchn's step lines | stderr: agent's own; steps redacted | replaced each run |
| `tasks/<id>/agent.log.jsonl` | a headless agent's JSON events, copied | redacted | replaced each run |
| `tasks/<id>/review.md` | Claude's headless result, written by kitchn | redacted | previous kept as `.prev` |
| `tasks/<id>/inspection.md` | Codex's headless result (`-o`) | agent's own | previous kept as `.prev` |
| `tasks/<id>/last-screen.txt` | the cook pane's last 200 lines, when tidy closes it | redacted | replaced |
| `tasks/<id>/report*.md`, `plan/` | copies of what the agent wrote in its worktree | agent's own | forever |
| `tasks/<id>/brief.md`, `fix-round<n>.md` | briefs | none (input) | replaced / forever |
| `tasks/<id>/meta.json`, `observed.json` | the task record; an incident's cause line | cause redacted | forever |
| `tasks/<id>/change.json`, `approval.json`, `draft.md`, `issues-created.json` | pull request and issue titles, URLs, numbers | none | forever |
| `jobs/<n>.json` | a job's name, command words, log path, its done, fail and progress patterns, when its end was told | command redacted | until `kitchn job forget` |
| a job's log (where the agent says) | the job's output | agent's own; its last whole line, as the board, `job list` and alerts show it, redacted (a line longer than the 8 KiB read is not shown) | the agent's |
| `projects/<p>/todos.json` | the owner's and the sous-chef's to-dos: whose, text, task, due time, when the sous-chef was handed it | redacted | open ones until done (at most 100 each); the newest 50 done |
| `projects/<p>/memory/…` | project facts, proposals, decision ledgers | none (facts the owner accepts) | forever |
| `config.json`, `standards/`, `rex/*.lua`, `next/`, `last-root`, `usage/`, `dishwash-preview.json`, `trash/*.json` | settings, fixed assets, issue lists, numbers, paths | none needed | — |
| `accounts/github/<login>/` | `gh`'s settings for one account, its token included (`hosts.yml`) | none: a secret, never shown | until `kitchn account remove`; folder 0700 |
| `*.lock`, `*.pid`, `jobs/*.exit` | pids, times, exit codes | none needed | — |

## Limits

- The filter knows shapes, not secrets: a password typed as plain prose
  ("the password is hunter2") passes, and so does a token of a kind it does
  not list. It errs towards taking out too much: a fragment such as a pull
  request comment anchor is dropped from every URL.
- A secret the owner passes to an agent on purpose through `kitchn tell` or
  a question reaches it redacted. The brief is the only path for one.
- Files older than this change keep their content until rewritten; the
  activity feed alone is redacted again when read.
- Lua's `io.open` cannot set a mode: `next/` and `last-root`, written by the
  palette, are made private at the next board or watcher start.
