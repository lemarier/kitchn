// Role cards are read from the repository's roles/ directory at build time so
// the site cannot drift from the contracts kitchn puts in its briefs.
const sources = import.meta.glob<string>("../../../../roles/*.md", {
  query: "?raw",
  import: "default",
  eager: true,
});

/** Brigade order, kitchen names and one-line jobs, keyed by role card file name. */
const BRIGADE = [
  [
    "chef-owner",
    "Owner",
    "You. Decide what gets cooked and say yes to each action that leaves your machine.",
  ],
  [
    "sous-chef",
    "Sous-chef",
    "Starts cooks with your yes, supervises them, and brings you what it can't answer.",
  ],
  [
    "station-cook",
    "Station cook",
    "Builds one task in its own worktree and branch, with proof it works.",
  ],
  ["commis", "Commis", "Bounded prep and research for a station."],
  ["expediter", "Expediter", "Checks the exact head against checks, reviewers and findings."],
  [
    "inspector",
    "Inspector",
    "The other agent: checks a finished result, read only, and tries to break it.",
  ],
  [
    "pass",
    "Pass",
    "Reads the commits a landing would push, read only, and sends back history that doesn't read well.",
  ],
  ["gardener", "Gardener", "Keeps issues specified, deduplicated and ready."],
  [
    "dishwasher",
    "Dishwasher",
    "Reclaims worktrees only with proof they're finished; keeps anything uncertain.",
  ],
] as const;

export interface Role {
  slug: (typeof BRIGADE)[number][0];
  kitchenName: string;
  job: string;
  function: string;
  responsibility: string;
  evidence: string;
  boundary: string;
}

function field(slug: string, text: string, label: string): string {
  const line = text.split("\n").find((l) => l.startsWith(`${label}: `));
  if (line === undefined) {
    throw new Error(`roles/${slug}.md has no "${label}:" line`);
  }
  return line.slice(label.length + 2).trim();
}

function parse(slug: Role["slug"], kitchenName: string, job: string): Role {
  const text = sources[`../../../../roles/${slug}.md`];
  if (text === undefined) {
    throw new Error(`roles/${slug}.md is missing`);
  }
  const heading = text.split("\n")[0];
  if (heading === undefined || !heading.startsWith("# ")) {
    throw new Error(`roles/${slug}.md must start with a "# " heading`);
  }
  return {
    slug,
    kitchenName,
    job,
    function: heading.slice(2).trim(),
    responsibility: field(slug, text, "Responsibility"),
    evidence: field(slug, text, "Evidence"),
    boundary: field(slug, text, "Boundary"),
  };
}

const known = new Set<string>(BRIGADE.map(([slug]) => `../../../../roles/${slug}.md`));
const unlisted = Object.keys(sources).filter(
  (path) => !path.endsWith("/README.md") && !known.has(path),
);
if (unlisted.length > 0) {
  throw new Error(`Role cards missing from the site's brigade order: ${unlisted.join(", ")}`);
}

export const roles: readonly Role[] = BRIGADE.map(([slug, name, job]) => parse(slug, name, job));
