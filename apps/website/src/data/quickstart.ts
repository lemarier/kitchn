// Your first kitchen, at /docs/start/quickstart/: one entry per step.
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

import { account, build, check, install, setup, start } from "./install";
import type { TermLine } from "./terminal";

const cmd = (text: string): TermLine => ({ tone: "cmd", text });
const dim = (text: string): TermLine => ({ tone: "dim", text });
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
    lede: "One command installs the latest release for Apple Silicon or Intel. It puts `kitchn` in `~/.local/bin` and starts nothing.",
    blocks: [
      {
        kind: "term",
        label: "In any terminal",
        lines: [
          cmd(install),
          dim("Checks the download against the release's SHA256SUMS."),
          dim("Says how to add ~/.local/bin to your PATH if it isn't there."),
        ],
      },
      {
        kind: "term",
        label: "Or build from source, with rustup and just",
        lines: [
          cmd(build.join(" && ")),
          dim(
            "Builds kitchn with the toolchain the repository pins. Make sure ~/.cargo/bin is on your PATH.",
          ),
        ],
      },
      {
        kind: "term",
        label: "Check it",
        lines: [cmd(check.version)],
      },
    ],
    worked: [
      "`kitchn --version` prints the version you just installed, such as `0.0.2`.",
      "`kitchn --help` lists `new`, `cook`, `land` and `setup`.",
    ],
  },
  {
    id: "setup",
    title: "Set up",
    lede: "Run `kitchn setup` in a Rex tab. It writes your settings, checks the tools kitchn uses, and asks before adding its palette to Rex's `init.lua`.",
    blocks: [
      {
        kind: "term",
        label: "In a Rex tab",
        lines: [
          cmd(setup),
          dim(
            "A form for your name, branch prefix, the cooks' agent, and which agent and model work each station.",
          ),
          dim("Saved to ~/.kitchn-rex/config.json."),
          dim("A check of Rex, gh, glab, claude and codex. Codex is optional."),
          dim("kitchn's skill, linked for Claude and Codex if you say yes,"),
          dim("and Rex's palette, added only if you say yes."),
        ],
      },
      {
        kind: "term",
        label: "For projects on GitHub, once per login",
        lines: [
          cmd(account),
          dim("gh asks how to sign in. kitchn keeps the login in a private folder"),
          dim("and starts nothing in a GitHub project without one."),
        ],
      },
    ],
    worked: [
      "`kitchn config` shows your settings; `kitchn config edit` opens them in your editor.",
      "`kitchn setup --check` shows the skill as installed, linked and loaded.",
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
          cmd(start),
          dim("Says where it is hosted: GitHub through gh, GitLab through glab,"),
          dim("Azure DevOps through az, or git only."),
          dim("Opens the sous-chef's tab, with the board above it."),
        ],
      },
    ],
    worked: [
      "A Rex tab shows the board on top and the sous-chef below it.",
      "Running `kitchn new` yourself means you trust the repository: if Claude Code or Codex asks, kitchn accepts for you and says so. It covers every kitchn worktree of the repository.",
      "Run `kitchn new` again any time to reopen what was closed.",
    ],
  },
  {
    id: "cook",
    title: "Start a cook",
    lede: "Tell the sous-chef what you want, or press `n` on the board. The sous-chef asks before it starts anything. A cook then gets its own worktree, branch and Rex tab, briefed with the issue or your words.",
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
      "A new tab runs the cook on a new branch named with your branch prefix.",
      "The cook edits and commits only in its own worktree. It never pushes or opens pull requests.",
      "A repository without a code host takes written tasks only.",
    ],
  },
  {
    id: "board",
    title: "Watch it on the board",
    lede: "The board above the sous-chef lists each task and its stage, with what needs you first. You do not need to read the cook's terminal.",
    blocks: [
      {
        kind: "term",
        label: "In a shell",
        lines: [
          cmd("kitchn status"),
          dim(
            "Open tasks and their state. kitchn peek <task> shows a task's latest activity and screen.",
          ),
        ],
      },
    ],
    worked: [
      "On the board, `j` and `k` move through the list, Enter opens the focused task, and `o` jumps to its tab.",
      "When a cook has a question it runs `kitchn ask` and stops. The sous-chef answers what its authority covers; the rest lands on the Questions view for you. Pick an option with its digit and confirm with Enter.",
      "`q` quits the board. The agents keep running.",
    ],
  },
  {
    id: "inspect",
    title: "Inspection and landing",
    lede: "When a cook believes it is done, the other agent (Codex for a Claude cook) checks its commits read only, in a pane under the cook's tab. The cook fixes what is real. After you and the sous-chef have reviewed the branch, `kitchn land` pushes it.",
    blocks: [
      {
        kind: "term",
        label: "In the sous-chef's tab or a shell",
        lines: [
          cmd("kitchn land <task> --dry-run"),
          dim("Runs the fixed checks on every commit and the read-only pass. Pushes nothing."),
        ],
      },
    ],
    worked: [
      "An inspection ends in a verdict: `sound`, `revise` or `blocked`, with findings.",
      "`kitchn land` refuses a branch with no recorded review of its exact tree. Only the project's sous-chef records one, with `kitchn land <task> --reviewed <sha>`.",
      "Pushing and opening a pull request wait for your yes, one action at a time.",
      "`kitchn tidy` and `kitchn dishwash` clean up finished tabs and worktrees, only with proof that nothing would be lost.",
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
