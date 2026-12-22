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
    command: "kitchn land",
    title: "Only reviewed work lands",
    text: "Fixed checks, your project's checks and a read-only pass run on the branch. It is pushed only when all of them hold.",
    href: "/docs/guides/land/",
  },
  {
    command: "kitchn plan",
    title: "A goal becomes issues",
    text: "Claude and Codex research it, a gardener writes the plan and has it inspected, and the issues come after your yes.",
    href: "/docs/guides/sous-chef/",
  },
  {
    command: "kitchn attach",
    title: "Adopt a pull request",
    text: "Tie a pull request that already exists to a cook, and kitchn follows it from there.",
    href: "/docs/guides/adopt/",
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
export type Builtin = { title: string; text: string };

export const builtins: Builtin[] = [
  // repo.rs: git-cow worktrees; config.rs: warmTarget.
  {
    title: "Cooks start warm",
    text: "With git-cow, a cook's worktree is a copy-on-write clone, build output and all.",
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
  // config.rs: askGuard.
  {
    title: "Questions go to the board",
    text: "A worker that asks in its terminal is sent back to ask with kitchn ask.",
  },
  // heartbeat.rs.
  {
    title: "Quiet cooks are noticed",
    text: "The heartbeat checks on a quiet cook and tells the sous-chef if it stays quiet.",
  },
  // CHANGES 0.2.0: failed runs.
  {
    title: "Failures say why",
    text: "A failed run says what went wrong, then is retried once or brought to you.",
  },
  // CHANGES 0.2.0: Rex restarts.
  {
    title: "Survives a Rex restart",
    text: "A board left as a bare shell is replaced, and the watcher comes back.",
  },
  // CHANGES 0.2.0: logs and records.
  {
    title: "No secrets in the logs",
    text: "Tokens, keys and credentialed URLs never reach kitchn's logs or records.",
  },
];
