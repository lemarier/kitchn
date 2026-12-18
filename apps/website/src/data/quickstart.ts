// The two-minute setup at /docs/start/quickstart/, one entry per step.
//
// Each terminal block holds at most one command, so its Copy button never
// starts two things at once; conversation blocks have no Copy button.
//
// Blocks show the commands to run and, in dim lines, what each one does, as
// the README and `kitchn <command> --help` describe it. They are not captured
// output: add real output only from a real run, with paths shortened and
// project names replaced by the acme example.
//
// Blocks marked `planned: true` show the intended behavior of features that
// are still being built; deploys list any that remain.

import type { TermLine } from "./terminal";

const cmd = (text: string): TermLine => ({ tone: "cmd", text });
const dim = (text: string): TermLine => ({ tone: "dim", text });
const ok = (text: string): TermLine => ({ tone: "ok", text });
const you = (text: string): TermLine => ({ tone: "you", text });

/** Terminal session: a command and what it prints. */
export interface TermBlock {
  kind: "term";
  label: string;
  planned?: true;
  lines: TermLine[];
}

/** A file the reader writes or reviews. */
export interface FileBlock {
  kind: "file";
  label: string;
  planned?: true;
  body: string;
}

export type Block = TermBlock | FileBlock;

export interface Step {
  id: string;
  title: string;
  /** One or two sentences: what this step does and why. */
  lede: string;
  blocks: Block[];
  /** How to tell the step worked. */
  worked: string[];
}

export const steps: Step[] = [
  {
    id: "install",
    title: "Install kitchn",
    lede: "Install the `kitchn` binary for your Mac, Apple Silicon or Intel. It goes into `~/.local/bin` and starts nothing on its own.",
    blocks: [
      {
        kind: "term",
        label: "In any terminal",
        lines: [
          cmd("curl -fsSL https://raw.githubusercontent.com/lemarier/kitchn/main/install.sh | sh"),
          dim("Picks your Mac's build and checks it against the release's SHA256SUMS."),
        ],
      },
      {
        kind: "term",
        label: "Before the first release: build from source",
        lines: [
          cmd(
            "git clone --branch david/kitchn-rex-house https://github.com/lemarier/kitchn && cd kitchn && just install",
          ),
          dim("Builds kitchn into ~/.cargo/bin. Needs rustup and just."),
        ],
      },
      {
        kind: "term",
        label: "Check it",
        lines: [cmd("kitchn --version"), ok("kitchn 0.2.0")],
      },
    ],
    worked: [
      "`kitchn --version` prints a version.",
      "`kitchn --help` lists `new`, `cook` and `setup`.",
    ],
  },
  {
    id: "skill",
    title: "Link the skill",
    lede: "kitchn's agents read the `kitchn-rex` skill. Link it into Claude Code's skills from a clone of the repository (the one you built from, if you did).",
    blocks: [
      {
        kind: "term",
        label: "In a clone of lemarier/kitchn",
        lines: [
          cmd(
            'mkdir -p ~/.claude/skills && ln -s "$PWD/skills/kitchn-rex" ~/.claude/skills/kitchn-rex',
          ),
        ],
      },
    ],
    worked: ["`~/.claude/skills/kitchn-rex/SKILL.md` exists."],
  },
  {
    id: "setup",
    title: "Set up",
    lede: "Run `kitchn setup` in a Rex tab. It writes your settings, checks the tools kitchn needs, and asks before adding its palette to Rex.",
    blocks: [
      {
        kind: "term",
        label: "In a Rex tab",
        lines: [
          cmd("kitchn setup"),
          dim("Your name, branch prefix and which agent works each station,"),
          dim("saved to ~/.kitchn-rex/config.json."),
          dim("A check of claude, codex, git and your code host's CLI."),
          dim("Rex's palette is changed only if you say yes."),
        ],
      },
    ],
    worked: [
      "`kitchn config` shows your settings and where they are stored; `kitchn config edit` opens them in your editor.",
      "`kitchn setup --yes` keeps the current settings and answers yes, for scripts.",
    ],
  },
  {
    id: "new",
    title: "Start a project",
    lede: "From inside a repository, `kitchn new` says where it is hosted, starts the watcher, and opens the sous-chef with its board in Rex.",
    blocks: [
      {
        kind: "term",
        label: "In your repository, such as ~/dev/acme-web",
        lines: [
          cmd("kitchn new"),
          dim("Says where it is hosted: GitHub through gh, GitLab through glab,"),
          dim("Azure DevOps through az, or git only."),
          dim("Opens the sous-chef's tab, with the board above it."),
        ],
      },
    ],
    worked: [
      "A Rex tab shows the board on top and the sous-chef below it.",
      "The sous-chef tells you in a few lines what is running, what needs you, and what it suggests next.",
      "Run `kitchn new` again any time to reopen them.",
    ],
  },
  {
    id: "cook",
    title: "Start a cook",
    lede: "Tell the sous-chef what you want, or press `n` on the board. It asks before it starts anything, then a cook gets its own worktree, branch and tab.",
    blocks: [
      {
        kind: "term",
        label: "In the sous-chef's tab",
        lines: [
          you("cook #42"),
          dim("The sous-chef names the cook it would start and asks."),
          you("yes"),
        ],
      },
      {
        kind: "term",
        label: "Or from a shell",
        lines: [cmd("kitchn cook 42"), dim('Or the task in words: kitchn cook "fix the footer".')],
      },
    ],
    worked: [
      "A new tab runs the cook in a fresh worktree on a new branch, briefed with the issue or your words.",
      "The board lists the task, and `kitchn status` shows its state.",
      "When the cook finishes, the other agent inspects it read only before anything is pushed.",
      "Pushing and opening the pull request wait for your yes on the board's Questions view or in the sous-chef's tab.",
    ],
  },
];

// A block with more than one command would copy two launches at once.
for (const step of steps) {
  for (const block of step.blocks) {
    if (block.kind === "term" && block.lines.filter((l) => l.tone === "cmd").length > 1) {
      throw new Error(`quickstart step "${step.id}": "${block.label}" holds more than one command`);
    }
  }
}
