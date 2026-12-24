# Review

Applies to expediters (pull requests) and inspectors (any result: a plan, a
note, a cook's work, a review).

## Scope

- A verdict belongs to one exact head. Name the base and head commits you
  reviewed; CI results and earlier comments count only for that head.
- Read the whole diff, including what was truncated, plus callers, contracts,
  tests and the repository's review rules. Do not claim to have read a document
  you did not open.
- A review authorizes reading and running checks. Edits, commits and posting
  happen only when the brief allows them.

## Follow the consequences

- Trace inputs through validation, state changes, persistence, external calls and
  outputs. Put first: hazards, authorization flaws, data loss, runtime failures,
  compatibility breaks, unbounded resource use, and partial failure without
  recovery.
- Check that the tests cover 3–4 distinct paths for changed nontrivial behavior
  and would catch the failure you suspect ([testing.md](testing.md)).
- Report structural cost when it is concrete: a special case in a shared flow,
  logic outside its owning module, a duplicate helper, a one-caller wrapper, an
  old API kept with no remaining users. Say what a simpler structure removes.
  A different taste without a concrete problem is not a finding.

## Prove findings

- Before reporting a defect, confirm its trigger and effect, look for a guard
  elsewhere, and read the existing tests. Prefer proving it by running something
  (a test, a command, a small reproduction) and say what you ran.
- Keep demonstrated defects apart from unverified concerns, and label which is
  which. Do not manufacture findings or block on style; formatting belongs to the
  linters.

## Report

Findings first, ordered by consequence. Each has the file and line, the trigger,
the effect, the evidence, and a concrete fix. Then the checks you ran and what
you could not check. If nothing actionable was found, say so and state the
limits; a clean review does not prove safety. Follow [writing.md](writing.md).
