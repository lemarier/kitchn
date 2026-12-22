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
    text: "What only you can do, such as a payment or a sign-in, waits on the To-do tab, the soonest due first.",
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
