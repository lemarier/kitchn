- A finished cook stacked on a pull request that was closed without merging
  is no longer told to open its own on top of it: the line says #N was closed
  and that the owner decides.
- The ready line says when a pull request's file list could not be read in
  full, so "no overlap" is not taken as certain.
- `kitchn plan waiting` offers the plans it can read when another's Rex
  server does not answer, and names that one: its JSON is now
  `{"plans": [...], "unknown": [...]}`.
- A file in a sous-chef's outbox that cannot be read, or a line that fails on
  its own, no longer stops the other lines: it stays, and watch.log names it.
