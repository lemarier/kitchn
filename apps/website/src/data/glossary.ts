// Shared by the landing page and the docs glossary.
export interface Term {
  term: string;
  kitchen?: string;
  meaning: string;
  landing?: true;
}

export const glossary: Term[] = [
  {
    term: "Owner",
    meaning:
      "You. You decide what gets cooked, answer the questions only you can, and say yes or no to every push, pull request, comment, label and cleanup. Merging stays with you.",
    landing: true,
  },
  {
    term: "Sous-chef",
    meaning:
      "An agent in its own Rex tab, one per repository or workspace: Claude Code unless you choose Codex. It starts cooks with your approval, reads their reports, answers what it can and brings you the rest.",
    landing: true,
  },
  {
    term: "Cook",
    kitchen: "station cook",
    meaning:
      "An agent working one task in its own worktree, on its own branch, in its own tab. It commits locally and never pushes.",
    landing: true,
  },
  {
    term: "Station",
    kitchen: "role",
    meaning:
      "One job with one owner, such as the cook who implements or the inspector who checks. Each station owes evidence and has a line it can't cross.",
  },
  { term: "Brigade", meaning: "All the stations together." },
  {
    term: "Task",
    kitchen: "order",
    meaning:
      "What a cook works on: an issue (a work item on Azure DevOps) or a task you wrote in your own words.",
  },
  {
    term: "Inspection",
    meaning:
      "The other agent checking a finished result, read only, in a pane under its tab. Its verdict is sound, revise or blocked.",
    landing: true,
  },
  {
    term: "Expediter",
    meaning:
      "An agent that reviews a pull or merge request at its exact head, read only. Codex unless you choose otherwise.",
  },
  {
    term: "Commis",
    meaning: "An agent that researches a question, read only, or drafts the project context.",
  },
  {
    term: "Pass",
    meaning:
      "An agent that reads the commits about to be pushed, read only, and passes the history or sends it back. Nothing is pushed on a send back.",
  },
  {
    term: "Gardener",
    meaning: "An agent that turns a goal into a plan and issues, created only after you approve.",
  },
  {
    term: "Fix round",
    meaning:
      "A fresh agent fixing a cook's branch from inspections, a review, pull request threads or your note. At most two rounds unless you allow more.",
  },
  {
    term: "Board",
    meaning:
      "The live view above the sous-chef: tasks and their state, open issues, the questions where you answer, the project's memory, and the settings.",
    landing: true,
  },
  {
    term: "Workspace",
    meaning:
      "A folder of several repositories started as one project, with one sous-chef and one board. Each task still works in one repository.",
    landing: true,
  },
  {
    term: "Code host",
    meaning:
      "Where a repository lives: GitHub through gh, GitLab through glab, Azure DevOps through az, or none (git only, written tasks).",
    landing: true,
  },
  {
    term: "Report",
    meaning:
      "What a cook hands over: outcome, head commit, each acceptance criterion with evidence, the checks it ran, the inspection rounds and what is still unverified.",
  },
  {
    term: "Evidence",
    meaning:
      "What a station hands over so you can check it: the exact commit, the checks run, findings and what's still unknown. Missing evidence is never success.",
    landing: true,
  },
  {
    term: "Brief",
    meaning:
      "The instructions a cook, inspector or sous-chef starts with: its role card, standards, authority and the task. `kitchn brief` shows it.",
  },
  {
    term: "Project memory",
    meaning:
      "Short facts the brigade learned about a project, such as a command that must pass. Every brief carries them; workers propose, the sous-chef or you accept.",
  },
  {
    term: "Project context",
    meaning:
      "An overview of the project a commis drafts from its default branch. Every brief carries it once you or the sous-chef accept it.",
  },
  {
    term: "Tidy",
    meaning:
      "Closing finished tabs and panes. The worktree stays, and `kitchn reopen` brings a cook back.",
  },
  {
    term: "Dishwash",
    kitchen: "dishwasher",
    meaning:
      "Moving a finished task's worktree to the trash, only with proof its work is safe elsewhere. Its commit is pinned first, and `--restore` brings it back.",
  },
  {
    term: "Watcher",
    meaning:
      "kitchn's background process in Rex. It follows tasks, delivers finished inspections to their cooks, tells the sous-chef what happened and closes finished tabs.",
  },
  {
    term: "Worktree",
    meaning:
      "A separate checkout of the repository for one cook, on its own branch. Worktrees with unpushed work are kept until you decide.",
  },
];
