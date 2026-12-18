---
title: Install
description: What kitchn needs, and how to build and install it.
---

kitchn runs on macOS with the Rex terminal app today. There is no prebuilt
binary or crates.io release yet: build it from source.

## What you need

- macOS with the Rex terminal app installed.
- [Claude Code](https://claude.com/claude-code) (`claude`), logged in.
  [Codex](https://github.com/openai/codex) is optional, for inspections.
- git, rustup and [just](https://just.systems).
- The CLI for where your code lives, logged in:

  | Code host | CLI |
  | --- | --- |
  | GitHub | `gh` |
  | GitLab (gitlab.com or self-hosted) | `glab` |
  | Azure DevOps | `az` with the `azure-devops` extension |

  A repository without a remote works too, with written tasks only.

## Build from source

```sh
git clone https://github.com/lemarier/kitchn && cd kitchn
just install
```

This builds `kitchn` into `~/.cargo/bin`. Make sure that directory is on your
`PATH`. rustup installs the toolchain pinned in the repository's
`rust-toolchain.toml`.

## Link the skill

kitchn's agents and some of its commands use the `kitchn-rex` skill. From the
kitchn checkout:

```sh
mkdir -p ~/.claude/skills
ln -s "$PWD/skills/kitchn-rex" ~/.claude/skills/kitchn-rex
```

## Check the install

```sh
kitchn --version
kitchn --help
```

Next: [the two-minute setup](/docs/start/quickstart/) runs `kitchn setup` and
boots your first repository.
