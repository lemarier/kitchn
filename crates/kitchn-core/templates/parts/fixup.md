- Repair a commit of your own branch with `git commit --fixup=<sha>`, naming
  the commit it repairs, never with a new fix commit: `kitchn land` folds
  each one into its commit before anything reads the history. Only a commit
  already pushed gets a fix commit of its own, as it is never rewritten.
