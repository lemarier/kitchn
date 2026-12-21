- The review desk's end-to-end test no longer fails when two of its commits
  are made within the same second.
- Tests that write a fake program (`rex`, `gh`, `cargo`) no longer fail now
  and then on Linux with "Text file busy". A new one goes through
  `test_exe::write`.
- `kitchn land` accepts a branch that is only behind its target and rebases
  it, alone or in a batch; only a conflict leaves it out.
- `kitchn land` no longer runs a check again because it passed in another
  session: what a cook's `--commits` passed counts at landing.
- `kitchn land` checks the commits of a batch faster: two branches at once,
  each reusing what the branch before it built.
