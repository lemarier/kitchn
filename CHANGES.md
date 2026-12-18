# What's new in kitchn

One section per version, newest first, in plain words: what a sous-chef or a
cook does differently. kitchn is built with this file and, after an update,
tells each sous-chef the sections it has not seen yet. `kitchn changes` prints
them.

## 0.2.0

- After an update, kitchn tells each sous-chef what changed, once. The
  sous-chef passes what applies on to its active cooks with `kitchn tell`, in
  a line or two. `kitchn changes [--since <version>]` prints these notes.
- A sous-chef whose project memory is empty is asked once to import 5 to 15
  durable facts from its journal and handoff with `kitchn remember`.
- Project memory: workers propose facts with `kitchn remember`, the sous-chef
  accepts or rejects them, and every brief carries the accepted ones.
- Project context: `kitchn context` has a read-only commis draft an overview
  of the project from origin's default branch; once the sous-chef accepts it
  with `kitchn context accept`, every brief carries it ahead of the memory.
  The heartbeat tells the sous-chef once when it goes stale.
- `kitchn hold <task>` keeps an inspection's hand-back from a cook until
  `kitchn hold --off <task>`.
- The board confirms an answer in a box before sending it.
- Two `kitchn fix` calls for one cook at once start one fixing agent; the
  other stops with "kitchn fix <task> is already running (round N)". A round
  that records no pane within 10 minutes is marked failed with its cause, and
  the next `kitchn fix` says so instead of taking it over.
- `kitchn boot` is now `kitchn new`.
- A worker that asks a question in its terminal is sent back once to ask it
  with `kitchn ask` (setting `askGuard`), and kitchn ships as macOS release
  binaries installed with `install.sh`.
- `kitchn board` is redrawn as one list of what needs you, what works and
  what settled, beside the focused item: answer a question there, or read a
  cook's report, inspection, branch and commits; only the keys that work on
  it show.
