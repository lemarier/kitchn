---
title: Updates
description: How to update kitchn, what restarts on the new version, and how each sous-chef is told what changed.
---

kitchn changes quickly, and agents that started before an update don't know
what changed. So each release carries its own notes, in plain words: what a
sous-chef or a cook now does differently.

## Update kitchn

```sh
kitchn update --check   # only says whether there is a newer release
kitchn update
```

`kitchn update` reads the latest GitHub release, downloads the archive for
this Mac's processor, checks it against the release's `SHA256SUMS`, and
replaces the `kitchn` you ran, in its own folder, in one rename. If a step
fails, the installed kitchn stays as it was. It never uses `sudo`: when it
cannot write to that folder, it says so and stops. Only you and a sous-chef
can run it, not a cook.

A kitchn built from source (`just install`, `cargo install`) is not
overwritten. Pull its checkout and run `just install` there; `kitchn update`
says so when there is a newer release.

kitchn 0.0.1 has no `kitchn update` yet. From that version, or to install a
release over any other, run the installer again:

```sh
curl -fsSL https://getkitchn.com/install.sh | sh
```

Check that `kitchn --version` prints the new version: if the download failed,
the old kitchn is still there.

Then run `kitchn setup`, which updates the agents' skill and the Rex palette.

### From 0.0.1

Two more steps, once, in your own terminal. A project on GitHub starts nothing
until its [account](/docs/guides/code-hosts/#github-accounts) is signed in for
kitchn, so add each GitHub login you use, then check them:

```sh
kitchn account add github <login>
kitchn account check
```

If you let Rex [bring kitchn's agents back](/docs/reference/rex/#after-a-rex-restart)
after a restart, its rules from 0.0.1 no longer do. Write them again, then
load them:

```sh
kitchn setup --rex-resume
rex config reload
```

## After an update

Once a new version is installed, by `kitchn update`, `install.sh` or
`just install`:

- Each project's board and the watcher restart on the new version. A running
  program keeps the binary it started with, so kitchn closes the old board's
  pane and opens a new one in its place, and starts the watcher again.
  `kitchn update` and `just install` do it at once; after any other install,
  the watcher's next keep-alive pass does. A pass starts every minute, and
  takes longer to finish with many projects. What was restarted is printed,
  and kept in each sous-chef's activity feed and in `watch.log`. An answer
  half typed on a board is lost when it restarts. A board you started
  yourself with `kitchn board` is left alone: quit it and start it again.

  In a pass, a project that takes more than two minutes is stopped and named,
  and the next one runs. All projects share four minutes: those not reached
  by then are named too, and go first in the next pass. To retry one at once,
  run `kitchn souschef ensure -C /path/to/project`. If the new watcher does
  not come up within a minute, kitchn says so: start it with
  `kitchn watch --background`. In all these cases the new version stays
  installed, and `kitchn update` ends with an error.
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
