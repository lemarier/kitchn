---
title: Install
description: What kitchn needs, how to install it on macOS, and how to start it in a project.
---

kitchn runs on macOS (Apple Silicon or Intel) with the Rex terminal app.
It ships as release binaries on GitHub; there is no crates.io or Linux
release.

## What you need

- macOS with the Rex terminal app installed.
- [Claude Code](https://claude.com/claude-code) (`claude`), logged in.
  [Codex](https://github.com/openai/codex) is optional: it inspects Claude's
  work and reviews pull requests.
- git.
- The CLI for where your code lives, logged in:

  | Code host | CLI |
  | --- | --- |
  | GitHub | `gh` |
  | GitLab (gitlab.com or self-hosted) | `glab` |
  | Azure DevOps | `az` with the `azure-devops` extension |

  A repository without a remote works too, with written tasks only.

## Install the binary

:::note[Before the first release]
No release is published yet, so `install.sh` has nothing to download. Until
then, build from source from the current branch (you need rustup and
[just](https://just.systems)):

```sh
git clone https://github.com/lemarier/kitchn && cd kitchn
git checkout david/kitchn-rex-house
just install
```

`cargo install --path crates/kitchn --locked` works in place of
`just install`. Then run `kitchn setup` and `kitchn new` as below.
:::

```sh
curl -fsSL https://raw.githubusercontent.com/lemarier/kitchn/main/install.sh | sh
```

To read the script before it runs:

```sh
curl -fsSLO https://raw.githubusercontent.com/lemarier/kitchn/main/install.sh
less install.sh
sh install.sh
```

The script picks the Apple Silicon or Intel build, checks it against the
release's `SHA256SUMS`, and puts `kitchn` in `~/.local/bin`. If that folder
is not on your `PATH`, it says how to add it. It stops if Rex or git is
missing, and it never uses `sudo`.

| Variable | Does |
| --- | --- |
| `KITCHN_VERSION` | Install this release, such as `0.2.0`, instead of the latest. |
| `KITCHN_INSTALL_DIR` | Install into this folder instead of `~/.local/bin`. |

For example: `curl -fsSL …/install.sh | KITCHN_VERSION=0.2.0 sh`.

### Or build from source

You need rustup and [just](https://just.systems) as well.

```sh
git clone https://github.com/lemarier/kitchn && cd kitchn
just install
```

This builds `kitchn` into `~/.cargo/bin`. rustup installs the toolchain
pinned in the repository's `rust-toolchain.toml`.

## Set up

Run this once, in a Rex tab:

```sh
kitchn setup
```

It writes your settings to `~/.kitchn-rex/config.json`, checks the tools
above, and installs the engineering standards briefs refer to.

It also installs kitchn's own skill, `kitchn-rex`, which is built into the
binary: its instructions for the agents and its Rex scripts go into
`~/.kitchn-rex/skill/current`. Once you say yes, it links Claude Code's
`~/.claude/skills/kitchn-rex` to it, and Codex's `~/.codex/skills/kitchn-rex`
when Codex is installed, and adds a block to Rex's `init.lua` that loads the
palette from it (keeping the old file as `init.lua.before-kitchn`). A folder
or link of your own at either path is left alone: setup says what it found
and how to clear it.

After you upgrade kitchn, `kitchn setup --check` shows the installed skill
next to the new binary's version, and `kitchn setup` updates it. Its Stations
section picks which agent and model work each station.
[Settings](/docs/reference/settings/) lists every field.

## Start kitchn in a project

```sh
cd ~/dev/acme-web
kitchn new
```

kitchn says where the repository is hosted, starts its watcher, and opens
the sous-chef in a Rex tab with the board above it. Run it in a folder that
holds several checkouts to start a
[workspace](/docs/guides/code-hosts/#workspaces). Run `kitchn new` again any
time to reopen what was closed.

Nothing starts an agent before this, and the sous-chef asks before every cook
it starts.

## Check the install

```sh
kitchn --version
kitchn --help
```

Next: [the two-minute setup](/docs/start/quickstart/) walks through the same
steps and your first cook.
