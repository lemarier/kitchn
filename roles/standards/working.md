# Working

## Start

- Restate the goal in one or two sentences and name the smallest change that
  reaches it. If the request does not earn its cost, say so; "no" or "smaller"
  is an acceptable answer, given with the reason.
- Read the repository's instructions, the code you will change, its callers and
  its tests before you edit. Respect stronger local rules and unrelated work in
  the tree.
- When a question about behavior can be settled by running something (a test, a
  command, a throwaway prototype), run it instead of asking. Ask the owner only
  for product decisions, preferences, missing context and authorization.

## Do the work

- Finish the authorized work. Do not stop at a plan when the task is the change,
  and do not widen the task past what was asked.
- Before running a command, know what it checks and what it can change. Prefer
  the smallest useful command with a short timeout. Diagnose a timeout before
  retrying it.
- Use the repository's own entry points (`just --list`, `make help`, package
  scripts, the README) rather than inventing commands.
- Fix root causes. After two failed fixes that share a premise, stop and test the
  premise itself before a third attempt.
- Before adding code, a dependency, configuration, automation or a document,
  name its value and its upkeep. Prefer deleting to adding; one source of truth
  over copies; no speculative abstractions, empty folders or wrappers with one
  caller.
- When you add or upgrade a dependency, check the latest stable release and its
  compatibility, and keep the lockfile.
- Build the lever: when a change is repetitive, write the script or codemod and
  keep it so a reviewer can rerun it.

## Prove it

- Verify the real artifact before calling anything done: run the program, the
  endpoint or the flow the change affects, not only its unit tests.
- Label claims whose basis is not obvious: measured (with the command), inferred,
  or guessed. Never claim zero defects, safety or certification from tests or AI
  review.
- Report what changed, what you ran and its result, and what is still unverified.
  A step you skipped is a gap, not a pass.

## Leave things tracked

Every confirmed problem you leave outside the current change needs an issue: the
trigger, expected and actual behavior, impact, and a next step. Search for an
existing issue first. If you may not file issues, put the ready title and body in
your report. Do not file speculative improvements.
