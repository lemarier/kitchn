# Testing

- Read the behavior contract, the existing tests and the repository's test
  commands. Use the existing runner and fixtures before adding tooling.
- For each changed nontrivial behavior, cover 3–4 distinct paths: normal success,
  invalid input, a boundary, and failure or recovery where it applies, plus every
  extra branch that matters. Equivalent happy-path inputs count once. For simple
  code, test the paths that exist and say why there are fewer.
- For a bug, reproduce it first and add a regression test that fails for that
  reason before the fix, where practical.
- Assert exact results, error variants, state changes and forbidden side effects.
  Never compute the expected value with the logic under test.
- Ask of every test: would it still pass if the output or side effect were wrong?
  If so it checks nothing; assert the result instead, or delete it. Typical
  offenders: only checking that a mock was called, restating constants, checking
  fixture data the code never touched. Fuzz and property tests whose property is
  "never panics" are the exception.
- Test the real implementation. Mock only external boundaries, and cover adapters
  with integration or contract tests. Inject time, randomness and I/O for
  determinism. Bound waits, isolate fixtures, clean up after failure. Normal
  tests never need live credentials or hardware.
- Unit tests for decisions, integration tests for components working together,
  end-to-end tests for critical flows. Property tests or fuzzing for wide input
  spaces; keep failing seeds.
- Never delete assertions, skip failures or loosen tolerances to get green.
- Run focused tests, then the repository's required checks for affected packages
  and their consumers. Report the commands, the paths covered, the results and
  the gaps. Coverage numbers do not prove correctness.
