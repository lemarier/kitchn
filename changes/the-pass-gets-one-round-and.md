- `kitchn land` folds `fixup!` and `squash!` commits into the ones they
  repair before it checks anything, signed; the branch follows. Cooks repair
  their own commits with `git commit --fixup=<sha>`.
- The pass judges how commits are grouped and whether each says why, not
  format, builds or word choice.
- The pass reads a branch in full once, however long, and lists every
  finding; after a send back it only checks that list, and kitchn drops new
  findings on commits it had read.
- A commit body may say "as ordered" or "as requested" of the product; only
  who asked in a review ("as the review asked") is refused.
- `kitchn land` refuses a commit not made, committed and signed as the
  project's identity (git's own settings while it has none). An adopted
  pull request keeps its authors.
- `kitchn land <task> --commits` runs every check landing makes itself.
  Cooks run it before they report, and the report names its result.
