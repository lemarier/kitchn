- Where a repository has a `changes/` folder, cooks write their changelog
  entry as `changes/<branch>.md`, not in CHANGES.md, so branches no longer
  conflict on it; the pass accepts that file as the entry.
