---
title: Updates
description: How to update kitchn, what restarts on the new version, and how each sous-chef is told what changed.
---

kitchn changes quickly, and agents that started before an update don't know
what changed. So each release carries its own notes, in plain words: what a
sous-chef or a cook now does differently.

## After an update

Install the new version the way you installed kitchn. From a release, run the
installer again:

```sh
curl -fsSL https://getkitchn.com/install.sh | sh
```

In a source checkout, pull and run `just install`. Either way, check that
`kitchn --version` prints the new version: if the download failed, the old
kitchn is still there. Then:

- Each project's board and the watcher restart on the new version. A running
  program keeps the binary it started with, so kitchn closes the old board's
  pane and opens a new one in its place, and starts the watcher again.
  `just install` does it at once; after any other install, the watcher's
  next keep-alive pass does, within a minute. What was restarted is printed,
  and kept in each sous-chef's activity feed and in `watch.log`. An answer
  half typed on a board is lost when it restarts. A board you started
  yourself with `kitchn board` is left alone: quit it and start it again.

- Each sous-chef is told the notes it has not had yet, once. An open
  sous-chef gets them when the watcher starts, or at its next keep-alive
  sweep; a closed or switched-off one gets them in its opening message when
  it next starts. Installing a version numbered lower than the last one it
  heard of counts as an update too.
- The sous-chef passes on what applies to its active cooks with
  `kitchn tell`, in a line or two.

Notes typed into an open sous-chef count as delivered once the line is sent.
Notes in an opening message count only once the sous-chef is seen starting
its first turn; if it was restarted before that, it gets them again.

## Read the notes yourself

```sh
kitchn changes                 # every version, newest first
kitchn changes --since 0.0.1   # only what came after 0.0.1
```

The same notes are in the repository's
[CHANGES.md](https://github.com/lemarier/kitchn/blob/main/CHANGES.md). Notes
for changes not released yet wait in its
[changes/](https://github.com/lemarier/kitchn/tree/main/changes) folder, one
file per change, and join CHANGES.md at the next release.
