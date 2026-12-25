- A change to documents only (`*.md`, `*.mdx`, none below `crates/` or named
  by Rust code) builds and tests nothing: the cook's brief says so, `kitchn
  land` skips its built-in commit check, and runs `just check-docs` instead of
  `just check` when the justfile has that recipe.
