## Self-check

Inspections keep finding the same few problems. Before you write the report,
ask each question of your own diff, fix what it turns up, and answer it in one
line under the report's `Self-check:` (`- Base: …`, one line per question):

- **Base**: Is the branch on its target's current head, so nothing in the diff only reflects older base code?
- **Races**: Does any check-then-act on shared state (records, files, panes, branches) run outside the lock that covers it?
- **Authority**: Who may run each new command, answer or effect, and is the caller checked from what kitchn gave it, not from a flag?
- **Effects**: When a call to Rex, git, a code host or an agent may have happened without confirming, is that recorded rather than retried blindly or taken as failed?
- **Errors**: Is any failure turned into a default, an empty value or a success where the caller should hear of it?
- **Environment**: Does any test read the real home, KR_HOME, git config, signing or PATH instead of a scratch one it set up?
- **Load**: Does any test depend on timing (a sleep, a deadline, a race won) instead of a fixed clock or a signal?
- **Untrusted**: Does text from issues, agents, panes or files reach a brief, a command line or a terminal without being labelled untrusted or validated?
- **Tests**: Would each new test fail if the code were wrong, and are invalid input, boundaries and failure paths covered?
- **Claims**: Does every claim in the report, docs and changelog entry match the commits, and does the diff stay within the task?
- **History**: Does each commit hold one logical change, with the refactors the feature needs first in their own commits, and each feature's docs and changelog entry in that feature's commit rather than a separate docs commit? Is every repair to a commit of this branch a `git commit --fixup=<sha>`, never a new fix commit? Where the repository has a `changes/` folder, the entry is a file `changes/<branch>.md` (the branch's last path part), never an edit to CHANGES.md.
- **Commits**: Does `{{ kitchn }} land {{ task_id }} --commits` pass at this head? It runs every check landing makes itself (identity, signatures, messages, names, secrets, fixups, a rebase onto the target, format and build of each commit). Answer with the line it printed.
