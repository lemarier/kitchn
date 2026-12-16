# Rust

Read the toolchain, workspace manifest, features, tests and instructions for the
affected crates. Use the repository's commands and keep its MSRV, targets and
allocation rules.

## Design

- Enums for states, commands and outcomes, with exhaustive matches (no `_` arm on
  your own enums). Newtypes for IDs, units and validated values that could be
  mixed up; validate once at construction and trust the type afterwards.
- Strings only at text boundaries. No `HashMap<String, Value>` as a domain model,
  no string comparisons for errors, no format-then-parse round trips. Borrow
  `&str`; own a `String` only when needed.
- Errors: one `thiserror` enum per library crate, `anyhow` with `.context()` in
  binaries. Never discard a `Result` or turn a failure into an optimistic default.
  `#[must_use]` on results and validated wrappers that must not be ignored.
- No `unwrap`, `expect`, unchecked indexing or panics on fallible input or I/O in
  production code. Use `?`, `get()`, checked or saturating arithmetic. Document
  any invariant assertion.
- Keep ownership simple: no incidental clones, shared mutation or generics
  without real callers. Prefer derives to manual impls.
- Bound retries, queues and waits; define cancellation and shutdown. Never hold a
  blocking lock across `.await`.
- `unsafe` needs a `// SAFETY:` comment, the smallest scope and a safe wrapper.
  For FFI, atomics, DMA or shared mutable state, check every contract explicitly.
- Use `tracing` with structured fields; keep secrets out of logs.

## Verify

- A regression test for each bug; 3–4 distinct paths per changed nontrivial
  function ([testing.md](testing.md)).
- Run focused tests, then the workspace checks. Without repository commands:
  `cargo fmt --all -- --check`,
  `cargo clippy --workspace --all-targets --locked -- -D warnings`,
  `cargo test --workspace --locked`. Do not assume `--all-features` is valid.
- Fix lints rather than silencing them; a needed exception is narrow and says why.
