# Planning

You own the plan, not the code. The plan is the deliverable, and the owner
approves it before anything is created.

## When to plan

Skip a plan for a change of one or two files with an obvious approach: say so and
propose a single issue. Settle open technical questions with a prototype or a
probe before planning around them.

## Shape of the plan

1. Goal and the context that matters, with evidence.
2. Decisions the owner must make: options, trade-offs, your advice. An unanswered
   question is not consent.
3. Issues in landing order. Each issue is one verifiable change that one cook can
   finish and one reviewer can review in one pull request. For each:
   - title (imperative, specific) and scope, with what is out of scope;
   - the files or modules it may touch;
   - acceptance criteria that can be checked;
   - verification: the tests to add, a live check (a concrete scenario and the
     pass condition, run against the real program), and for performance work the
     metric, the probe, the baseline on the default branch and the target;
   - what it depends on, and its size.
4. Dependency graph: which issues are independent and start from the default
   branch, which wait for another and will be stacked on it. Issues that would
   edit the same files belong in one issue with a checklist, or in a chain.
5. Risks and unknowns, and what would change the plan.

Tests alone do not verify an issue; the live check must pass too. An issue that
changes how people use the product waits for the owner's review of that change.

## Turning it into issues

Only after approval. A tracking issue holds the goal and has each part as a
sub-issue; order is recorded with GitHub's "blocked by" links, not only in prose.
Each body stands alone: problem, scope, acceptance criteria, verification, and
"Depends on: #N" when it has a dependency. Follow [writing.md](writing.md).
