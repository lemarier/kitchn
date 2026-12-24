import { rexDownload } from "./install";

// The landing page's roles. Each links to its card in the docs
// (src/lib/roles.ts reads roles/*.md).

export type Role = {
  /** The role card's file name under roles/. */
  slug: string;
  name: string;
  /** What the role does in the order a task moves: plans, builds... */
  verb: string;
  job: string;
  /** Where the role stops, from the brigade table in the docs. */
  limit: string;
  who: string;
};

export const roles: Role[] = [
  {
    slug: "sous-chef",
    verb: "Plans",
    name: "Sous-chef",
    job: "Plans the work, starts a cook for each task, and keeps the board up to date.",
    limit: "It never writes code or merges.",
    who: "One per project",
  },
  {
    slug: "station-cook",
    verb: "Builds",
    name: "Cook",
    job: "Builds in its own Rex tab, worktree, and branch. One writer owns the task.",
    limit: "It never pushes or opens a pull request.",
    who: "One per task",
  },
  {
    slug: "inspector",
    verb: "Checks",
    name: "Inspector",
    job: "The other agent reads the finished work and looks for what the cook missed.",
    limit: "Read only: it never edits or posts.",
    who: "Independent review",
  },
  {
    slug: "chef-owner",
    verb: "Decides",
    name: "You",
    job: "Answer the questions that matter and approve an external action before it happens.",
    limit: "Nothing leaves your machine without your yes.",
    who: "Always in charge",
  },
];

/** What else comes with kitchn, each with the command that does it and the
 *  guide that explains it. Only what has landed. */
export type Feature = { command: string; title: string; text: string; href: string };

export const features: Feature[] = [
  {
    command: "kitchn ask",
    title: "Questions wait on the board",
    text: "An agent asks and stops. You answer once, on the board or from your phone, and the answer is typed into its tab.",
    href: "/docs/guides/questions/",
  },
  {
    command: "kitchn todo",
    title: "Your own list, on the board",
    text: "What only you can do, such as a payment or a sign-in, waits on the To-do tab, the soonest due first. The sous-chef's own follow-ups come after it.",
    href: "/docs/guides/board/#to-do",
  },
  {
    command: "kitchn land",
    title: "Only reviewed work lands",
    text: "Fixed checks, your project's checks and a read-only pass must hold before the push. Several branches can land as one batch, with one combined check.",
    href: "/docs/guides/land/",
  },
  {
    command: "kitchn plan",
    title: "A goal becomes issues",
    text: "Claude and Codex research it, a gardener writes the plan and has it inspected, and the issues come after your yes.",
    href: "/docs/guides/sous-chef/",
  },
  {
    command: "kitchn expedite",
    title: "A desk for pull requests",
    text: "Reviews queue and run two at a time, with a second read after the author's fixes. They post only on your yes.",
    href: "/docs/reference/review-desk/",
  },
  {
    command: "kitchn identity",
    title: "One identity per project",
    text: "Each project has its own GitHub account and commit author, and its commits are signed when you set signing.",
    href: "/docs/guides/code-hosts/#github-accounts",
  },
  {
    command: "kitchn job",
    title: "Long commands report back",
    text: "A build or a script runs in the background and shows on the board. When it ends on its own, the cook that started it is told how.",
    href: "/docs/guides/jobs/",
  },
  {
    command: "kitchn remember",
    title: "A memory per project",
    text: "Short facts the brigade learns go into every later brief, kept outside the repository.",
    href: "/docs/guides/memory-and-context/",
  },
  {
    command: "kitchn dishwash",
    title: "Cleans up with proof",
    text: "Finished worktrees go to the trash only when nothing in them would be lost, and can come back.",
    href: "/docs/guides/tidy-and-dishwash/",
  },
];

/** The small things kitchn does without being asked, each checked against
 *  the code: the setting or module named in the comment. */
export type Builtin = {
  title: string;
  text: string;
  /** An optional tool that adds to it, and the command that installs it. */
  extra?: { name: string; href: string; install: string; does: string };
};

export const builtins: Builtin[] = [
  // warm.rs: a clone of the nearest warm target/, with its mtimes.
  {
    title: "Cooks start warm",
    text: "A new worktree starts from a copy-on-write clone of a recent Cargo build when there is one, and rebuilds only what changed.",
    // repo.rs: git-cow makes the worktree when it is on PATH.
    extra: {
      name: "git-cow",
      href: "https://github.com/gabrielkoerich/git-cow",
      install: "cargo install git-cow",
      does: "clones the worktree's files the same way.",
    },
  },
  // launch.rs: CARGO_BUILD_JOBS and RUST_TEST_THREADS per agent.
  {
    title: "The machine is shared",
    text: "Each agent gets its share of the cores, so several cooks can build at once.",
  },
  // disk.rs: the disk pass.
  {
    title: "Disk keeps itself",
    text: "Idle worktrees' build output is trimmed. A warm seed you name is kept.",
  },
  // headless.rs: Codex out of credits falls back to Claude.
  {
    title: "A spare agent",
    text: "When Codex is out of credits, a read-only check runs with Claude, and says so.",
  },
  // ready.rs: told once per head, by the stop hook or the watcher.
  {
    title: "Finished work is noticed",
    text: "When a cook's branch is ready to land, the board shows it and the sous-chef is told.",
  },
  // heartbeat.rs.
  {
    title: "Quiet cooks are noticed",
    text: "The heartbeat checks on a quiet cook and tells the sous-chef if it stays quiet.",
  },
  // CHANGES 0.0.1: failed runs.
  {
    title: "Failures say why",
    text: "A failed run says what went wrong, then is retried once or brought to you.",
  },
  // CHANGES 0.0.1: Rex restarts.
  {
    title: "Survives a Rex restart",
    text: "A board left as a bare shell is replaced, and the watcher comes back.",
  },
  // CHANGES 0.0.1: logs and records.
  {
    title: "No secrets in the logs",
    text: "Tokens, keys and credentialed URLs never reach kitchn's logs or records.",
  },
];

/** What Rex gives kitchn, and what kitchn does with it. Rex's part is from
 *  its own site and docs (superlogical.com/rex), named in each comment with
 *  the kitchn code that uses it. */
export type RexPoint = {
  title: string;
  /** What Rex does. */
  rex: string;
  /** What that lets kitchn do, in kitchn's own code today. */
  kitchn: string;
  href: string;
};

export const whyRex: RexPoint[] = [
  // Rex: docs/what-is-rex; iOS release notes 0.1.2-preview.2196 (120 Hz).
  // kitchn: board/rail.rs, the layout under 60 columns.
  {
    title: "A real iPhone app",
    rex: "Rex is native on iPhone and iPad. With Smooth Scrolling on, terminal history scrolls at 120 Hz on ProMotion screens.",
    kitchn:
      "So kitchn can put its whole board on your phone: follow the cooks, tap an answer, send it.",
    href: "/docs/guides/board/#on-a-phone",
  },
  // Rex: the Protocol and Fast points on superlogical.com/rex.
  // kitchn: launch.rs, a tab per task.
  {
    title: "Fast while everything streams",
    rex: "Rex's protocol is designed for low latency and high throughput, so your keys stay responsive while other panes print.",
    kitchn:
      "So kitchn can run several cooks at once, each in its own tab, while you talk to the sous-chef.",
    href: "/docs/concepts/roles/",
  },
  // Rex: docs/automate/cli, lua-events. kitchn: rex.rs, watch.lua.
  {
    title: "Built for agents to drive",
    rex: "The rex command opens tabs, splits panes, types into them and reads their screens. Lua scripts react to what happens.",
    kitchn:
      "So kitchn can open a tab per task, type your answer into it, and hand finished work to its next role.",
    href: "/docs/reference/rex/#the-watcher",
  },
  // Rex: docs/build/program-status. kitchn: state.rs, board_status.rs.
  {
    title: "Agents say how they are doing",
    rex: "A program can tell Rex that it is working, waiting on you, done or failed, and Rex shows it on the tab.",
    kitchn:
      "So kitchn can move a task on the board when its agent's status changes, and flag the board's tab when you are needed.",
    href: "/docs/guides/board/#the-status-badge",
  },
  // Rex: docs/features/session-restore. kitchn: resume.rs, sous.rs.
  {
    title: "Sessions that come back",
    rex: "Closing the app stops nothing. When the server restarts, Rex restores every tab and pane, and restarts the programs you trust it to.",
    kitchn:
      "So kitchn can bring its agents back in the same conversation, once you add its trust rules.",
    href: "/docs/reference/rex/#after-a-rex-restart",
  },
  // Rex: docs/linux/remote-access, `rex hosts --help`. kitchn never names a
  // server (rex.rs), so this promises nothing beyond the board on a phone.
  {
    title: "Your other machines, too",
    rex: "A Rex app connects to servers on macOS, Linux, FreeBSD and Windows, over SSH or Tailscale. One flag points the rex command at any of them.",
    kitchn:
      "That is how your phone reaches the board on your Mac. kitchn itself runs its cooks on that Mac.",
    href: "/docs/reference/rex/#other-machines",
  },
];

/** A tool's mark, drawn by Landing.astro from its owner's own file. */
export type ToolMark = "rex" | "claude" | "openai" | "github" | "gitlab" | "azure";

/** The tools kitchn works with, each linked to its official page and shown
 *  with its owner's mark, unmodified. */
export type Tool = {
  name: string;
  href: string;
  /** What kitchn does with it, checked against the module in the comment. */
  text: string;
  mark?: ToolMark;
};

export const tools: Tool[] = [
  // setup.rs: needed. The icon is the one in Superlogical's press kit.
  {
    name: "Rex",
    href: rexDownload,
    text: "Required. kitchn runs inside it, and each cook gets its own tab.",
    mark: "rex",
  },
  // config.rs: the stations' default agents; each can be Codex. The Claude
  // Spark, from Anthropic's press kit (anthropic.com/press-kit).
  {
    name: "Claude Code",
    href: "https://claude.com/claude-code",
    text: "The default agent for the sous-chef and the cooks.",
    mark: "claude",
  },
  // setup.rs: optional. The OpenAI Blossom, from openai.com/brand: Codex's
  // own logo is the Blossom with its name.
  {
    name: "Codex",
    href: "https://openai.com/codex/",
    text: "Optional. Inspects Claude's work and reviews pull requests, or cooks if you choose.",
    mark: "openai",
  },
  // code_host.rs. The Invertocat, unmodified, from brand.github.com, which
  // allows it to say that a project integrates with GitHub.
  {
    name: "GitHub",
    href: "https://cli.github.com",
    text: "Issues, pull requests and checks, through gh.",
    mark: "github",
  },
  // code_host.rs. The one-colour logomark, from about.gitlab.com's press kit.
  // GitLab asks for the symbol and the statement under the list.
  {
    name: "GitLab™",
    href: "https://docs.gitlab.com/cli/",
    text: "Issues, merge requests and pipelines, through glab.",
    mark: "gitlab",
  },
  // azure.rs. From Microsoft's Azure icon set, which has it in colour only
  // (learn.microsoft.com/azure/architecture/icons).
  {
    name: "Azure DevOps",
    href: "https://learn.microsoft.com/en-us/azure/devops/cli/",
    text: "Work items, pull requests and their build checks, through az.",
    mark: "azure",
  },
  // repo.rs. It has no mark.
  {
    name: "git-cow",
    href: "https://github.com/gabrielkoerich/git-cow",
    text: "Optional. Makes a cook's worktree a copy-on-write clone of a warm one.",
  },
];
