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
      "You. You decide what gets cooked, answer the questions only you can, and say yes or no to every push, pull request, comment, label, merge and cleanup.",
    landing: true,
  },
  {
    term: "Sous-chef",
    meaning:
      "A Claude Code session in its own Rex tab, one per repository or workspace. It starts cooks with your approval, reads their reports, answers what it can and brings you the rest.",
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
    term: "Fix round",
    meaning:
      "A fresh agent fixing a cook's branch from inspections, a review, pull request threads or your note. At most two rounds unless you allow more.",
  },
  {
    term: "Board",
    meaning:
      "The live view above the sous-chef: tasks and their state, the Questions tab where you answer, and the settings.",
    landing: true,
  },
  {
    term: "Workspace",
    meaning:
      "A folder of several repositories booted as one project, with one sous-chef and one board. Each task still works in one repository.",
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
