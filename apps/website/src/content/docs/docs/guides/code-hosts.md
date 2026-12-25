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

A project on GitHub needs an account signed in for kitchn, once, in your own
terminal:

```sh
kitchn account add github
```

`gh` asks how to sign in, and keeps the token in a private folder under
kitchn's home (`accounts/github/<login>`), not in the Keychain. Your own `gh`
login and your global git config stay as they are. Add one account for each
GitHub login you use.

Each project then gets one identity: the account that can push to it, and that
account's name, email and signing key for its commits. `kitchn new` infers it;
when several accounts can push, it says which, and you name one with
`kitchn identity set --account <login>`. Every `gh` call kitchn makes for the
project runs as that account, and so do `gh` and git in its agents' panes: in
a login shell, after Rex restarts, and when kitchn reopens them. A `GH_TOKEN`
or `GITHUB_TOKEN` in Rex's environment does not replace it.

In those panes and when `kitchn land` pushes, git reaches GitHub over HTTPS as
the account, even when the remote is `git@github.com:owner/name` or
`ssh://git@github.com/owner/name`: over SSH, your key would decide who pushes.
The remote itself is not changed. Two kinds of setup still use your SSH key: a
remote that names a host alias from `~/.ssh/config` (`git@work:owner/name`),
and a global git config that turns `https://github.com/` addresses into SSH
ones. A push can only do what the account's login allows; `kitchn account add`
asks for the scopes it needs, workflow files included.

When the account is not signed in, or its folder holds someone else's login,
nothing starts, and kitchn says which command fixes it. It never uses another
account. Projects on GitLab or Azure DevOps have no named accounts: they use
`glab` or `az` as you are logged in, and get no GitHub account. See
[`kitchn account`](/docs/reference/cli/#kitchn-account) and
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
