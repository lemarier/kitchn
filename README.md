# kitchn

kitchn runs your coding agents as a kitchen brigade in
[Rex](https://getkitchn.com/docs/reference/rex/) terminal tabs. Each task goes
to one cook, an agent with its own worktree and branch, and a live board shows
what is running and what needs you. Finished work is inspected read only, and
nothing is pushed or posted until you say yes to that one action.

It runs Claude Code, with Codex for second opinions, and works with GitHub,
GitLab, Azure DevOps and plain git repositories.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/lemarier/kitchn/main/apps/website/src/assets/scenes/board-wide-board-dark.png">
  <img alt="The kitchn board: tasks that need you and tasks in progress on the left; on the right, a question asking whether to push a branch and open its pull request, with the commits a yes would send." src="https://raw.githubusercontent.com/lemarier/kitchn/main/apps/website/src/assets/scenes/board-wide-board-light.png">
</picture>

## Why Rex

Rex has a native iPhone app, a command line and Lua events that agents can
drive, and sessions that come back after a restart. So kitchn can give every
task its own tab, react when an agent needs you, and put the board on your
phone. [Why Rex, point by point](https://getkitchn.com/#why-rex).

## Install

You need macOS (Apple Silicon or Intel) with Rex, git, and
[Claude Code](https://claude.com/claude-code) logged in. For your code host,
have `gh` installed, or `glab` or `az` logged in.
[Codex](https://github.com/openai/codex) is optional.

```sh
curl -fsSL https://getkitchn.com/install.sh | sh
```

This installs the [latest release](https://github.com/lemarier/kitchn/releases/latest)
into `~/.local/bin`, after checking it against the release's checksums.

To build from source instead, with rustup and [just](https://just.systems):

```sh
git clone https://github.com/lemarier/kitchn && cd kitchn
just install   # into ~/.cargo/bin
```

kitchn is in development and changes quickly. `kitchn update` installs the
latest release; [Updates](https://getkitchn.com/docs/guides/updates/) says how
to update a source build.

## Quick start

In a Rex tab:

```sh
kitchn setup                  # once: settings, tool checks, the agent skill
kitchn account add github     # on GitHub, once per login: signs it in for kitchn
cd /path/to/your/repository
kitchn new                    # opens the sous-chef, with the board above it
```

The sous-chef is the agent you talk to. Tell it "cook #42" or "fix the flaky
login test", or press `n` on the board. It asks before it starts a cook.

## Documentation

- [Introduction](https://getkitchn.com/docs/start/introduction/): how kitchn
  works and what it never does on its own
- [Your first kitchen](https://getkitchn.com/docs/start/quickstart/): from
  setup to a finished task pushed
- Concepts: [the brigade](https://getkitchn.com/docs/concepts/roles/) and
  [authority](https://getkitchn.com/docs/concepts/authority/)
- Reference: [CLI](https://getkitchn.com/docs/reference/cli/) and
  [settings](https://getkitchn.com/docs/reference/settings/)

## Development

Read [CONTRIBUTING.md](https://github.com/lemarier/kitchn/blob/main/CONTRIBUTING.md) first. The checks need rustup, just,
Python 3.11+, actionlint and shellcheck.

```sh
cargo fetch --locked   # the checks run offline after this
just check             # the full checks; `just website-check` for the website
just --list            # every other recipe
```

Report vulnerabilities privately, as [SECURITY.md](https://github.com/lemarier/kitchn/blob/main/SECURITY.md) describes.

## License

[MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option. Files
adapted from other projects keep their notices: see [NOTICE.md](https://github.com/lemarier/kitchn/blob/main/NOTICE.md) and
[roles/standards/NOTICE.md](https://github.com/lemarier/kitchn/blob/main/roles/standards/NOTICE.md).

The kitchen idea, and parts of the engineering standards, come from Lauren
Tan's work, including [pstack](https://github.com/cursor/plugins/tree/main/pstack).
