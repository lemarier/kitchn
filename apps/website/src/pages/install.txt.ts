// getkitchn.com/install.txt: instructions for a coding agent (Claude Code,
// Codex) that a reader asks to set kitchn up. Its commands come from
// src/data/install.ts, the same data as the install guide.
import {
  account,
  build,
  check,
  firstRequest,
  install,
  llms,
  openRex,
  rexDownload,
  setup,
  site,
  start,
} from "../data/install";

const block = (lines: string[]) => lines.map((l) => `    ${l}`).join("\n");

export const text = `kitchn: setup instructions for a coding agent

You are helping a person install kitchn on their Mac. kitchn runs a brigade
of coding agents inside the Rex terminal app: a sous-chef per project, a cook
per task, and an inspector that reviews the work. The install guide for
people is ${site}/docs/start/install/.

kitchn is in development and changes quickly. Install it from the latest
release with ${site}/install.sh; building from source is
the fallback.

Rules, for the whole setup:

- Ask before every install and every change to the machine, and wait for a
  yes. Say what you will run and why.
- Never use sudo.
- Never download or run an installer on your own. Give the person the link
  and let them install it. The one exception is kitchn's own install.sh, in
  step 3, once the person says yes.
- Never edit the person's shell or editor configuration (.zshrc, .bashrc,
  init.lua and the like). kitchn setup asks before its own changes; leave
  those to it. If something has to go on PATH, tell the person what to add.
- Never copy, print or move credentials or tokens. Logging in to gh, glab,
  claude or codex is the person's to do.
- Never answer one of kitchn setup's questions yourself, and never pass
  --yes to it.
- If a step fails, stop, show the error, and ask how to go on.

1. Check the machine

Run these and report what is there and what is missing, in one short list:

    sw_vers -productVersion        (macOS; kitchn needs macOS)
    git --version
    gh --version                   (GitHub; or glab for GitLab, az for Azure DevOps)
    claude --version               (Claude Code)
    codex --version                (Codex, optional: it inspects Claude's work)

kitchn needs git, and Claude Code or Codex logged in. The code host's CLI
(gh, glab or az) is needed for that host. glab and az must be logged in; for
GitHub, once kitchn is installed, the person signs in themselves, in their own
terminal:

${block([account])}

A repository without a remote works with written tasks only. Offer the person
the steps; install nothing without their yes.

2. Rex

Check whether Rex is installed: the rex command, or Rex in /Applications.
If it is not, give the person this link and wait until they say Rex is
installed:

    ${rexDownload}

Once it is installed and not running, you may open it (opening an app
changes nothing):

    ${openRex}

Rex also has an iPhone app, to follow the board from a phone.

3. Install kitchn

With the person's yes:

${block([install])}

The script picks the Apple Silicon or Intel build, checks it against the
release's SHA256SUMS, and puts kitchn in ~/.local/bin. It stops if Rex or git
is missing, and never uses sudo. If the person wants to read it first, show
them ${site}/install.sh.

It worked only if it printed "✓ Installed kitchn" with the version and the
path. Do not go by the exit status: a failed download can still exit 0, and
an older kitchn may answer the version check below.

If that line is missing, show the error and stop. If the person would rather
build from source, that needs rustup (https://rustup.rs) and just
(https://just.systems), which are theirs to install. With their yes, in a
folder they choose:

${block(build)}

This builds kitchn with the toolchain the repository pins and puts kitchn in
~/.cargo/bin.

Either way, if the folder kitchn went into is not on PATH, tell the person
what to add; do not edit their shell configuration. Then check it:

${block([check.version])}

4. Set kitchn up

kitchn setup asks for the person's name, branch prefix, and which agent and
model work each station, checks the tools above, installs kitchn's skill,
and asks before linking it for Claude and Codex and before adding its
palette to Rex. It asks before each change. Ask the person to run it in a Rex
tab:

${block([setup])}

If you can relay its questions, you may run it instead: put each question to
the person and type only their answer. Never answer for them.

5. Start a project

Before this step, read ${llms}: kitchn's whole documentation as plain text
(${site}/llms.txt points to smaller parts: getting started, guides, reference). Use it to answer the person's
questions and to explain what each command will do before you run it.

Ask the person which repository to start with, and what they would like
done first in it: a bug to fix, a feature, a question about the code. In
that repository, with their yes:

${block([start])}

kitchn says where the repository is hosted, starts its watcher, and opens
the sous-chef in a Rex tab with the board above it. Running it means the
person trusts that repository: when Claude Code or Codex asks whether to trust
it, kitchn accepts for them and says so. Tell them that before you run it. If
kitchn says a GitHub account is missing, the person runs the command it names.
Point them at the board: what needs them comes first, and questions are
answered there.

Then hand their first request to the sous-chef, in their own words, from the
same repository:

${block([firstRequest])}

The sous-chef plans it and asks on the board before it starts a cook. Do not
start cooks or other agents yourself.

6. Stop and summarise

Stop here. Summarise in a few lines what you installed, what you changed,
what the person still has to do (anything missing from step 1, a PATH line),
what you handed to the sous-chef, and where to read on:
${site}/docs/start/quickstart/.
`;

export function GET(): Response {
  return new Response(text, { headers: { "Content-Type": "text/plain; charset=utf-8" } });
}
