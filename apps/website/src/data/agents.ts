import { type SimpleIcon, siClaude, siGithub, siGitlab } from "simple-icons";

/** Names the landing page cycles through in "A brigade for ___". */
export const brigadeFor = [
  "Claude Code",
  "Codex",
  "GitHub",
  "GitLab",
  "Azure DevOps",
  "your repositories",
];

/** The agents that can work a station. */
export const agents: { name: string; icon?: SimpleIcon }[] = [
  { name: "Claude Code", icon: siClaude },
  { name: "Codex" },
];

/** Where a repository can live, and the CLI kitchn reaches it through. */
export const codeHosts: { name: string; icon?: SimpleIcon; cli: string }[] = [
  { name: "GitHub", icon: siGithub, cli: "gh" },
  { name: "GitLab", icon: siGitlab, cli: "glab" },
  { name: "Azure DevOps", cli: "az" },
  { name: "No code host", cli: "git only" },
];
