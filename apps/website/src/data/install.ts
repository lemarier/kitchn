// How to install kitchn, in one place: the landing page, the install guide,
// Your first kitchen and getkitchn.com/install.txt (the instructions an
// agent follows) all read their commands from here, so they cannot drift.

export const site = "https://getkitchn.com";
export const repository = "https://github.com/lemarier/kitchn";
export const rexDownload = "https://www.superlogical.com/rex";

/** What a reader pastes into their agent. */
export const agentPrompt = `Read ${site}/install.txt and set me up.`;

/** Build from source: no release is published yet. */
export const build = [`git clone ${repository} && cd kitchn`, "just install"];

export const check = { version: "kitchn --version", help: "kitchn --help" };

export const setup = "kitchn setup";

export const start = "kitchn new";

/** The open command for Rex, once it is installed. */
export const openRex = "open -a Rex";

/** The person's first request, handed to the project's sous-chef. */
export const firstRequest = 'kitchn souschef tell "<what the person said>"';

/** What an agent reads to learn kitchn: the docs, as plain text. */
export const llms = `${site}/llms-full.txt`;
