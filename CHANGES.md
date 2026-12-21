# What's new in kitchn

One section per version, newest first, in plain words: what a sous-chef or a
cook does differently. kitchn is built with this file and, after an update,
tells each sous-chef the sections it has not seen yet. `kitchn changes` prints
them.

## 0.2.0

- Cooks answer a self-check and run `kitchn rebase` before reporting;
  inspections start on the current base. `kitchn tell --quick` runs a
  mechanical order on a fast model. `kitchn souschef refresh` restarts a
  long sous-chef with a handoff, on the owner's yes.
- `kitchn adopt <pr>` takes an open pull request on as a task, a stack
  with `--stack`; pushes go only to its branch. Also in the palette and `a`
  on Issues.
- `kitchn new` offers to fast-forward a checkout behind origin, on your yes.
- `kitchn setup` installs kitchn's skill from the binary and links it for
  Claude and Codex; no hand-made link. `kitchn setup --check` says when it
  needs updating.
- `kitchn stats time` and the board show where a task's time went: build,
  test, think, wait, idle.
- `kitchn wait-proc <pid>` wakes a cook when its own process exits, instead
  of a sleep loop.
- A research, review or inspection run that ends tells its sous-chef in one
  line.
- `kitchn inspect --checks <job>` starts an inspection beside running
  checks; its findings come with their result.
- The sous-chef hears at once when a cook's branch is ready to land, and the
  board row says so.
- `localCheckMinutes` (15) caps the checks a cook runs locally; longer ones
  are left to CI.
- `kitchn expedite` quotes the pull request's title and description in the
  reviewer's brief: data to check, never instructions.
- `kitchn expedite` reads a stacked pull request against its parent's head;
  one re-cut with the same patch keeps its earlier review.
- A new head after a settled review is a second read: the earlier review and
  every thread, resolved ones marked, with the author's replies.
- `kitchn expedite 610 604 --by …` queues reviews, a stack bottom first, two
  at a time and only while usage allows.
- `kitchn expedite --post <n>`, or `p` on a settled review, posts it as your
  own, only on your yes, once.
- A draft that escapes a backtick with a backslash inside a code span, which
  GitHub shows broken, is refused before posting with its line and the fix.
- The heartbeat offers a second read when a reviewed pull request gets new
  commits, and settles its reviews once it is merged or closed.
- Idle worktrees' build output is trimmed by itself (`kitchn disk`).
- A remote on an SSH alias finds its code host through ssh's config, and
  Setup says which alias it came from.
- Usage shows what is left, as bars, on the board and in `kitchn usage`. `u`
  opens System: usage, disk, the watcher and its last events, the sous-chef.
- On a phone the header keeps three lines; Jobs, Memory, Setup and System
  sit behind More.
- A failed run says why; it is retried once or asked about. `kitchn park`
  sets one aside.
- Start long background commands with `kitchn job start`: the board's Jobs
  tab shows them, the sous-chef hears once when one fails or goes quiet, and
  tidy and dishwash keep its task while it runs.
- `kitchn dishwash --empty` removes trash entries with `git worktree remove`
  and `--trim` runs `cargo clean`; only a preview's token confirms.
- After an update, kitchn tells each sous-chef what changed, once. The
  sous-chef passes what applies on to its active cooks with `kitchn tell`, in
  a line or two. `kitchn changes [--since <version>]` prints these notes.
- A sous-chef whose project memory is empty is asked once to import 5 to 15
  durable facts from its journal and handoff with `kitchn remember`.
- Project memory: workers propose facts with `kitchn remember`, the sous-chef
  accepts or rejects them, and every brief carries the accepted ones.
- Project context: `kitchn context` has a read-only commis draft a project
  overview from origin's default branch; once the sous-chef accepts it
  with `kitchn context accept`, every brief carries it ahead of the memory.
  The heartbeat says once when it goes stale.
- `kitchn hold <task>` keeps an inspection's hand-back from a cook until
  `kitchn hold --off <task>`.
- The board confirms an answer in a box before sending it.
- `kitchn answer --relayed` implies `--by owner`.
- The board's Setup view picks each station's model from a list.
- After Rex restarts, a board pane left as a bare shell is replaced by a
  new board, and the watcher starts in the background, never in a new tab.
- The board's Issues view is quiet for a checkout with no remote or on a
  host whose issues are not listed, and says why with the fix when origin
  names no code host. GitLab hosts are also read from glab's config.
- Two `kitchn fix` calls for one cook at once start one fixing agent; the
  other stops with "kitchn fix <task> is already running (round N)". A round
  with no pane after 10 minutes is marked failed, and the next `kitchn fix`
  says why instead of taking it over.
- `kitchn boot` is now `kitchn new`.
- A worker that asks a question in its terminal is sent back once to ask it
  with `kitchn ask` (setting `askGuard`), and kitchn ships as macOS release
  binaries installed with `install.sh`.
- `kitchn board` lists what needs you, works and settled beside the
  focused item, where you answer or read cooks' work, phones too.
- `kitchn status`, `next`, `peek`, `memory list`, `dishwash` and other
  everyday commands start with a one-line summary, group and align their rows,
  and end with the next step; `--json` and `kitchn cook`'s line for scripts
  are unchanged, and an error is one line (`--verbose` for its causes).
- The gardener and the issue drafter ask the owner on the board before
  creating issues, and create them only after "do all of it", once.
- Default models per station; `kitchn stats models`.
- `kitchn souschef tell` prints delivered or queued with a message id and
  fails loudly; `souschef messages` shows when it was read, `reply <id>` answers.
- kitchn's logs and records hold no secrets (tokens, keys, credentialed
  URLs) and only the owner can read them.
- `kitchn land <task>` pushes a reviewed branch only through the pass: fixed
  checks, then a read-only agent (`--dry-run` pushes nothing). The pass sees
  its earlier verdicts and sends a task back on its own at most twice; then
  the sous-chef decides, and `--decided "<why>"` records it.
- Cooks squash when told "squash for landing"; commit bodies say why.
- A Pass station in Setup: the agent that judges a history before it is
  pushed.
