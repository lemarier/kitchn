// The landing page's command explorer.
//
// These are examples, not captured output. "With the sous-chef" entries are
// an illustrative conversation in the sous-chef's tab, against the example
// repository acme/app; "From a shell" entries show a command and, in dim
// lines, what it does as its `--help` says. Keep every line within what the
// README and `kitchn <command> --help` describe.
//
// Entries marked `planned: true` show the intended behavior of features that
// are still being built; deploys list any that remain.

/** `you` is the person's line inside an agent session. */
export type Tone = "cmd" | "you" | "out" | "dim" | "ok" | "warn";
export interface TermLine {
  tone: Tone;
  text: string;
}
export type Group = "With the sous-chef" | "From a shell";
export interface TermCommand {
  id: string;
  group: Group;
  label: string;
  planned?: true;
  summary: string;
  docs: string;
  lines: TermLine[];
}

const cmd = (text: string): TermLine => ({ tone: "cmd", text });
const out = (text: string): TermLine => ({ tone: "out", text });
const dim = (text: string): TermLine => ({ tone: "dim", text });
const ok = (text: string): TermLine => ({ tone: "ok", text });
const warn = (text: string): TermLine => ({ tone: "warn", text });
const you = (text: string): TermLine => ({ tone: "you", text });

export const commands: TermCommand[] = [
  {
    id: "cook",
    group: "With the sous-chef",
    label: "cook #42",
    summary: "Start a cook on an issue",
    docs: "/docs/guides/sous-chef/",
    lines: [
      you("cook #42"),
      out("#42 Export orders as CSV. Nothing else touches the orders page."),
      warn("Start a cook on #42 with Claude Code, in a new worktree and branch?"),
      you("yes"),
      ok("Cook #42 started in its own tab. I'll tell you when it reports."),
    ],
  },
  {
    id: "written",
    group: "With the sous-chef",
    label: "fix the footer",
    summary: "Start a cook on a task in your own words",
    docs: "/docs/guides/sous-chef/",
    lines: [
      you("fix the footer: the copyright year is hard-coded"),
      warn("Start a cook on that written task, with Claude Code?"),
      you("go"),
      ok("Cook started. Its brief is your words; there is no issue."),
    ],
  },
  {
    id: "push",
    group: "With the sous-chef",
    label: "push it",
    summary: "Send finished work out, one yes per action",
    docs: "/docs/concepts/authority/",
    lines: [
      out("Cook #42 is done. Inspection: sound after one fix round."),
      out("Its report: every acceptance criterion met, tests for the export pass."),
      warn("Push the branch? The board shows the 3 commits and 5 files."),
      you("push it"),
      ok("Pushed."),
      warn("Open the pull request? That's a separate yes."),
      dim("A yes covers that one action, never the next."),
    ],
  },
  {
    id: "status",
    group: "From a shell",
    label: "kitchn status",
    summary: "Open tasks and their state",
    docs: "/docs/reference/cli/#kitchn-status",
    lines: [cmd("kitchn status"), dim("One line per open task and its state; --json for scripts.")],
  },
  {
    id: "peek",
    group: "From a shell",
    label: "kitchn peek",
    summary: "A task's latest activity and screen",
    docs: "/docs/reference/cli/#kitchn-peek",
    lines: [
      cmd("kitchn peek <task>"),
      dim("Its activity feed and latest screen, without opening its tab."),
    ],
  },
  {
    id: "tell",
    group: "From a shell",
    label: "kitchn souschef tell",
    summary: "Say something to the sous-chef",
    docs: "/docs/reference/cli/#kitchn-souschef",
    lines: [
      cmd("kitchn souschef tell 'what should we do next?'"),
      dim("Typed into this project's sous-chef; a closed one is reopened with the line."),
    ],
  },
  {
    id: "board",
    group: "From a shell",
    label: "kitchn board",
    summary: "Every project's board",
    docs: "/docs/guides/board/",
    lines: [
      cmd("kitchn board"),
      dim("Tasks, questions and sous-chefs for every project."),
      cmd("kitchn board acme-web"),
      dim("Just one project's."),
    ],
  },
];
