# Working in Kitchen

Read `CONTRIBUTING.md` and the engineering standards in `roles/standards/`:
`working.md`, `writing.md`, `testing.md`, `rust.md`, and the domain files your
change touches. Read `commits.md` before Git publication. kitchn builds these
standards into its default guidance; the rules below apply alongside them.

Kitchen is lemarier's project. Preserve third-party notices without attributing
new Kitchen work to another organization. Product roles and house rules must
remain separate from the standards used to develop this repository.

- `crates/kitchn-core`: task records, settings, the Rex client and brief templates.
- `crates/kitchn`: the `kitchn` executable and its code hosts (GitHub, GitLab, Azure DevOps).
- `skills/kitchn-rex/`: the agent skill and kitchn's Rex scripts.
- `roles/`: role cards and the engineering standards (`roles/standards/`).
- `crates/*/tests/`: Rust integration tests.
- `changes/`: one change note per branch, `changes/<branch>.md` (see its README).
  Add yours there; `CHANGES.md` is edited only at release, by `just changelog`.
- `.github/workflows/check.yml`: host validation, without publication authority.

Use `just --list` for exact commands and `just check` for required validation.

Keep workflow decisions independent of any one code host. Require explicit backend
capabilities; missing evidence or unsupported capabilities are not success.
House identity, credential access, posting destinations, task authority, and
decision revision must agree before an external effect. Installing Kitchen does
not grant authority. Keep private context and operational history house-scoped.

Honor issue dependencies and file ownership. Use one writer per branch and
coordinate shared contract/manifest changes. Do not start workers or schedules
merely because a role exists. Do not alter live agent tabs or clean up sessions
without applicable authority.

## Code Review Rules

Read `roles/standards/review.md` and the relevant domain standards.

- Review the requested revision and real callers. Report trigger, consequence,
  and location; distinguish verified defects from speculation.
- Use typed state, IDs, units, errors, and exhaustive transitions. Validate
  external inputs; avoid production panics, stringly typed contracts, swallowed
  errors, unbounded retries, and locks held across unrelated I/O.
- Verify task ownership, durable intent, idempotency, uncertain external outcomes,
  cancellation, and restart recovery. Prevent duplicate writers/consumers.
- Require exact-revision evidence and scoped approvals. Reject cross-house
  access, stale approvals, secret exposure, and authority expansion.
- Installer changes must preserve local files and the last verified snapshot on
  failure. Check redirected paths and partial activation; legitimate managed
  skill links are intentional.
- Cleanup needs positive ownership and preservation evidence, rechecked before
  effects. Resource age or terminal silence alone never establishes safety.
- Require meaningful success, invalid-input, boundary, and failure/recovery tests
  for nontrivial behavior. Never confuse mocks, CI passes, or model agreement
  with live runtime or physical evidence.
- Workflows need bounded execution and minimal token permissions. Untrusted PR
  code must not receive base-repository secrets. Review-only work cannot publish
  or operate equipment. A review request authorizes findings, not fixes.
- Preserve licenses and notices, avoid duplicate findings, and report validation
  gaps. Hosted review following these rules must be observed, not inferred from
  syntax checks.
