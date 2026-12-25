- `kitchn land` runs a repository's checks in a sandbox: they read none of
  your logins, Keychain or other files of your home but toolchains, reach no
  ssh-agent or Rex, and write only to the checkout, build caches and temporary
  folders. When the sandbox cannot be applied, nothing lands.
  It does not hide what a running program of yours has in its environment:
  keep logins in files.
- Checks get a short list of variables (`PATH`, `CARGO_HOME`, `RUSTFLAGS`…)
  and not your git or npm settings: one that needs another variable sets it
  itself.
