# Website scenes

The landing page's pictures are scenes: real terminal panes, recorded and
played back in the browser by xterm.js inside kitchn's own window and phone
frames. No screenshot of anyone's screen is involved.

## Record

```sh
just website-scene            # every scene
just website-scene board-wide # one
```

The recipe builds kitchn, then `record.py` starts its own Rex server on a
temporary socket with a scratch `KR_HOME` and a demo repository
(`demo-repo.sh`: acme's storefront, made up). It runs each pane's command in
a Rex block of the scene's size, types the scene's steps, samples every block
with `rex capture --format vt`, and writes `src/data/scenes/<name>.json`.
`poster.mjs` then draws each pane's last frame, light and dark, with the same
renderer in headless Chrome (`src/assets/scenes/`). The page shows a poster
until the renderer loads, and readers who prefer reduced motion see that
frame live.

Needs: rex, Python 3, Node, Google Chrome. Nothing touches the Rex server or
kitchn home you work in.

## Add a scene

Write `scenes/<name>.json`, record it, and place it on the page with
`<Scene name="<name>" width={…} />` (`src/components/Scene.astro`).

```json
{
  "frame": "window",
  "title": "acme · kitchn",
  "tabs": ["kitchen", "#37 fix the flaky login redirect test"],
  "activeTab": 0,
  "layout": { "row": [{ "pane": "cook" }, { "pane": "board" }] },
  "alt": "What the scene shows, for readers who cannot see it.",
  "record": {
    "seconds": 20,
    "every": 0.25,
    "setup": ["optional shell commands run in the demo repository first"],
    "panes": {
      "cook": {
        "cols": 66, "rows": 30,
        "command": ["bash", "--noprofile", "--norc", "-i"],
        "steps": [{ "at": 1, "type": "git status\r" }]
      },
      "board": {
        "cols": 74, "rows": 30,
        "command": ["kitchn", "board", "--demo"],
        "steps": [{ "at": 5, "keys": "\u001b[B" }]
      }
    }
  }
}
```

- `frame`: `window` (title bar, tabs, panes side by side) or `phone`.
- `scheme`: `dark` keeps the scene dark for every reader. Leave it out and
  the scene follows the reader's light or dark. Codex needs it: it paints its
  bands for the dark terminal it was recorded in, and light mode's dark text
  cannot be read on them.
- `layout.row`: the panes left to right; each is as wide as its columns.
- `type` is typed a few characters at a time; `keys` is sent at once (arrows,
  Tab, Enter, Esc).
- `kitchn` in a command is the kitchn just built. Panes see `KR_HOME` (the
  scratch home), `REX_SERVER` (the scratch server) and the demo repository as
  their working folder.

### Tabs

A window scene can switch tabs, as Rex does: `layout.tabs` in place of
`layout.row` gives each of the scene's `tabs` its own row of panes, and
`record.switches` says when each tab comes to the front, in order:

```json
"layout": { "tabs": [{ "row": [{ "pane": "sous" }, { "pane": "board" }] }, { "row": [{ "pane": "cook" }] }] },
"record": {
  "switches": [
    { "after": 20, "tab": 1 },
    { "when": "asked the sous-chef", "pane": "cook", "after": 4, "tab": 0 }
  ]
}
```

- A switch waits until its `pane` shows its `when` text, then `after` more
  seconds; either may be left out, not both. `activeTab` is in front at
  the start.
- Every tab's panes add up to the same columns and rows, so the window
  keeps its size.
- Every pane records the whole time; the frames of a tab that is behind
  are dropped, but for the screen it opens on and its last frame (its
  poster).

Every pane of a scene plays on one clock, paced or not, and loops
together, so what one pane shows stays in step with the others. A switch
after the last frame is held for `maxGap` seconds (one second without a
`pace`) before the scene loops.

### Real agents

A scene can run a real kitchen instead of the demo board: `cook.json`,
`land.json` and `brigade.json` start real Codex agents on the scratch server.
Their recording takes minutes and calls the models.

Everything a scene runs, its setup and every block of its Rex server, has a
home of its own at the scratch root, built from nothing of yours: `HOME`,
`CODEX_HOME` (`.codex`), `TMPDIR`, `USER` and `PATH` (its `bin`, then the
system's) point into it, and git reads its `.gitconfig` (Dana,
`dana@example.com`, unsigned). Its Codex config is written: memories off and
the demo repository trusted. So no agent reads your git identity, Codex
memories, instructions, hooks or sessions, and `~` reads as `~`. `rex` and `codex`
are linked into its `bin`, and the scene's `.codex/auth.json` is a link to your
Codex login (`$CODEX_HOME` or `~/.codex`): the one thing taken from it, never
copied, so a token refresh reaches your own file. With no login there, a scene
with Codex stations stops before it starts, recording nothing. Should Codex
put a file of its own in place of the link, the recorder writes no scene,
keeps the root and says so: that file may hold your only current login, or be
older than your own if you signed in again since. The message says how to tell.
Rex still puts its own install folder on each block's `PATH`.

The fields they use:

- `config`: kitchn's settings for the scratch home (`config.json`): the owner's
  name, the branch prefix and each station's agent.
- `setup`: shell commands run in the demo repository before recording;
  `kitchn new`, `kitchn cook "…"` and `kitchn wait` start the kitchen.
  `setupSeconds` (default 120) bounds each.
- `attach` in place of `command`: record a block kitchn opened, the first whose
  label starts with `block` in a window whose label starts with `window`.
- `when` in place of `at`: a step waits until its pane shows that text, then
  `after` more seconds (default 0).
- `prompts`: a question an agent asks in any block and the keys that answer
  it, once per block. Never a trust prompt: the scene's Codex config
  trusts the demo repository already.
- `pace`: plays the recording `speed` times faster, with no pause longer than
  `maxGap` seconds and no two frames closer than `minGap`.

The scratch root is `/tmp/ks-cook` for every scene, so scenes record one
at a time; the recorder refuses to start while it exists. It is short so
paths rarely wrap, and every
frame shows it as `~` (`~/acme-storefront`), as if the scene ran in a home
of its own. The recorder copies kitchn into the root, so briefs name that copy,
and on exit it stops every process started from the root (the watcher,
sous-chef launchers, headless inspections) and removes it.

Keep scenes to made-up projects and names. A pane that runs an agent shows
whatever the agent prints. The recorder refuses a recording, writing nothing,
when a frame shows your home folder, login name or git email, a machine
folder (`/private`, `/var/folders`, `/tmp/`, `/Users/`, `/home/`, also when a
path wraps across rows), a cost, a token count, or an email address outside
example.com; kitchn's status line is
turned off (`KR_STATUSLINE`) so Claude's does not show your own. Still look at
every frame before committing: the real board shows your agents' usage bars
and your free disk space.
