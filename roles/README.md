# Kitchen roles

The eight cards in this directory are generic responsibility and evidence
contracts. They start no processes and grant no authority. House specializations
and repository instructions are loaded separately from task-pinned revisions.

[`standards/`](standards/README.md) holds the engineering standards workers read
with their card: how to work, write, research, plan, test, commit, stack and
review, plus Rust, TypeScript and embedded rules. kitchn lists the ones each
brief needs. They are not role cards.

## Set up a repository

Run `kitchn setup` once on a machine: it writes your settings, checks the tools
kitchn needs, installs the standards and, after asking, its palette in Rex.
`kitchn setup <project>` sets one project's GitHub account, branch prefix and
agent.

Then run `kitchn new` inside the repository. It finds where the repository is
hosted, starts the watcher, and opens the project's sous-chef with the board in
Rex; run it again to reopen them. kitchn writes nothing into the repository
itself. Workers get their card and the standards in their brief; nothing here
starts a worker or grants authority.
