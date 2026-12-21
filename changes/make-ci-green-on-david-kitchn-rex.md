- The review desk's end-to-end test no longer fails when two of its commits
  are made within the same second.
- Tests that write a fake program (`rex`, `gh`, `cargo`) no longer fail now
  and then on Linux with "Text file busy". A new one goes through
  `test_exe::write`.
