# Change notes

Each change that a sous-chef or a cook would notice adds one file here,
`changes/<branch>.md`, named after the last part of its branch:
`david/quiet-board` writes `changes/quiet-board.md`. Don't edit
[CHANGES.md](../CHANGES.md): it holds the released notes, and a file per
branch means two branches never conflict on it.

A file holds one or more list items and nothing else, no headings, in plain
words: what a sous-chef or a cook does differently. Keep them short; a
continuation line is indented by two spaces:

```markdown
- `kitchn status` starts with a one-line summary, and ends with the next
  step.
- The board confirms an answer in a box before sending it.
```

At release, `just changelog` moves every file's items, in file name order, to
the top of the version's section in CHANGES.md and deletes the files
([docs/release.md](../docs/release.md)). `just check` refuses a file it could
not join.
