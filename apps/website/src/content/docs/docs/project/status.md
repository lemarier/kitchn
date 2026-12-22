---
title: Project status
description: What kitchn does today, and what comes next.
---

kitchn is early and changes quickly. It runs on Rex: the agents work in Rex
terminal tabs beside you. It runs on macOS, Apple Silicon or Intel, from
release binaries or a source build; there is no crates.io or Linux release.
`kitchn changes` lists what changed in each version.

## Working today

- **Install and setup.** A source build, and `install.sh` for both Mac
  architectures once the first release is published; `kitchn setup` for your settings, a check of the tools, the
  standards and the Rex palette, after you agree.
- **Projects.** `kitchn new` starts a sous-chef and live board per repository,
  or one for a folder of repositories run as a workspace.
- **Code hosts.** GitHub (`gh`), GitLab (`glab`, gitlab.com or self-hosted),
  Azure DevOps (`az`), or none, with written tasks only.
- **The brigade.** Cooks with a worktree, branch, brief and tab per task;
  inspections by the other agent, read only; fix rounds from inspections,
  reviews, pull request threads or your note; pull request reviews at the
  exact head (`expedite`, `verdict`); research; plans turned into issues
  after your approval; issues drafted with you.
- **Stations.** Pick Claude or Codex, and a model, for each station, globally
  or per project.
- **The board.** Tasks, issues, questions, memory and setup in one view, a
  confirm box before any answer is sent, and a status badge in Rex.
- **Questions.** From cooks to the sous-chef to you, each answered once, with
  a guard that sends a question asked in a terminal back through
  `kitchn ask`.
- **Project memory and context.** Facts the brigade learns and an overview of
  the project, in every brief once accepted, kept outside the repository.
- **Update notes.** After an update, each sous-chef is told what changed,
  once.
- **Upkeep.** The watcher, heartbeat and watchdog; `tidy` for finished tabs;
  `dishwash` for finished worktrees, only with proof and reversible; disk
  space and build output.

[The CLI reference](/docs/reference/cli/) lists every command.

## What's next

- **A redesign of the board.**
- **A model picker** for the stations, in place of typing a model's name.

[Open issues](https://github.com/lemarier/kitchn/issues) list the rest.
