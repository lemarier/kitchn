---
title: Updates
description: How kitchn tells each sous-chef what changed after an update, and how to read the notes yourself.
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
