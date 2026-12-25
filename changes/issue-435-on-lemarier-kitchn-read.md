- `kitchn fold <task>` folds a finished cook's fixups and signs its commits,
  for the sous-chef and the owner; same files on the same base keep the
  review and the inspection.
- `kitchn land` refuses the reviewed files on another base: they are other
  changes there, so review them again.
- Asking to push refuses unsigned commits wherever git is set to sign.
