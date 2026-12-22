---
title: Code hosts and workspaces
description: GitHub, GitLab, Azure DevOps or plain git, and starting a folder of repositories as one project.
---

## Where your code lives

`kitchn new` reads the repository's remote and says where it is hosted. Each
host is reached through its own CLI, which must be installed and logged in:

| Host | CLI | Notes |
| --- | --- | --- |
| GitHub | `gh` | Issues, pull requests and CI. `kitchn next` ranks open issues. |
| GitLab | `glab` | gitlab.com, or any self-hosted GitLab `glab` is logged in to, such as `git.example.org/team/app`. Agents say merge request, not pull request. |
| Azure DevOps | `az` with the `azure-devops` extension | Work items stand in for issues; pull requests and pipelines through `az`. |
| None | git only | No issues, pull requests or CI. Cooks work from your written tasks, and a push sends only the branch. |

The host goes into every brief, so agents use the right CLI and the right
words. Whatever the host, every push, pull or merge request, comment and label
waits for your yes.

If your remote points at a GitLab that `glab` is not logged in to, kitchn
treats the repository as git only and tells you how to log in:
`glab auth login --hostname <host>`. Run `kitchn new` again afterwards.

### GitHub accounts

When you use more than one GitHub account (say a personal one and a work one,
both logged in to `gh`), each project gets one identity: the account that can
push to it, and that account's name, email and signing key for its commits. `kitchn new`
infers it, and asks on the board when several accounts can push;
`kitchn identity set` changes it. Every `gh` call kitchn makes for the project
runs as that account, kitchn's tabs commit as it, and a push is not asked for
while a commit on the branch is by someone else. Your global git config and
`gh`'s active account stay as they are. See
[`kitchn identity`](/docs/reference/cli/#kitchn-identity).

## Workspaces

A folder that is not itself a git checkout but holds several (say
`~/dev/acme/` with `acme-api/`, `acme-web/` and `acme-docs/`) starts as one
**workspace**:

```sh
cd ~/dev/acme
kitchn new
```

A workspace has one sous-chef and one board for all its repositories, which
can be on different code hosts. Each task still works in exactly one
repository: name it when you start the cook.

- On the board, press `n` and start with the repository:
  `acme-web: fix the footer`.
- From a shell:

  ```sh
  kitchn cook -C ~/dev/acme --repo acme-web "fix the footer"
  kitchn cook -C ~/dev/acme "acme-web: fix the footer"
  ```

A cook may read across the workspace's repositories, but it writes only in
its own.
