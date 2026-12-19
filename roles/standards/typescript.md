# Node and TypeScript

Read the workspace, `packageManager`, Node pin, scripts, TypeScript config and
test runner. Use the package manager and lockfile the repository already has;
never add a second lockfile. Use its scripts and formatter/linter; do not add an
overlapping one or silence lint errors.

## Design

- Strict types. External data is `unknown` until validated, ideally by the
  schema that owns the type; derive types from that schema or generated client.
- No `any`, unproved non-null assertions or double casts hiding a real problem.
  Prefer `satisfies` to `as`; a type guard checks every property it claims.
- Discriminated unions for states and errors instead of optional-field bags.
  Exhaustive switches end with a `default` that assigns to `never` and throws.
  Brand IDs and units when mixing them is a real risk.
- Await every promise or handle its completion and errors explicitly. Bound
  retries, queues and external work; define timeouts, cancellation, cleanup and
  partial failure. Reconcile an uncertain write before retrying it.
- Never swallow errors or fall back optimistically. Authorization stays on the
  trusted side; secrets stay out of logs and client bundles.

## Verify

- 3–4 distinct paths per changed nontrivial behavior, through the real interface,
  including malformed input, boundaries and dependency failure
  ([testing.md](testing.md)).
- Run the declared lint, typecheck, test and build scripts for the affected
  packages and their consumers. A build does not replace tests. Do not invent
  script names.
- Check a new dependency's latest stable release and keep the lockfile; CI
  installs from the frozen lockfile.
