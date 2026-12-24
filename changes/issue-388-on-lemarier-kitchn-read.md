- `kitchn fix` keeps the previous report when its `Head:` is a short sha of
  the round's head, or a commit with the same tree (fixups folded, a rebase
  that changed nothing), and says so. It refuses only when the trees differ
  or git cannot resolve the named head.
