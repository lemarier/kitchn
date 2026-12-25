- Agents commit unsigned, as the project's identity. `kitchn fold <task>`
  folds a finished cook's fixups and signs its commits, for the sous-chef and
  the owner; same files on the same base keep the review and the inspection.
- An unsigned cook branch is reported ready, with a word to sign it first.
- `kitchn land` refuses the reviewed files on another base: they are other
  changes there, so review them again.
- Asking to push refuses unsigned commits wherever git is set to sign.
