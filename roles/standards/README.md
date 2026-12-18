# kitchn standards

How every kitchn worker works, whatever the repository. kitchn lists the files a
worker must read in its brief, chosen by role and by the checkout's stack.

| File | Read by |
| --- | --- |
| [working.md](working.md) | everyone |
| [writing.md](writing.md) | everyone |
| [research.md](research.md) | commis |
| [planning.md](planning.md) | gardener |
| [testing.md](testing.md) | cook, gardener, expediter, inspector |
| [commits.md](commits.md) | cook, and the sous-chef before any push or PR |
| [stacking.md](stacking.md) | a cook whose branch is stacked, the sous-chef when shipping a stack |
| [review.md](review.md) | expediter, inspector |
| [rust.md](rust.md) | any code role when the checkout has Cargo.toml |
| [typescript.md](typescript.md) | any code role when the checkout has package.json |
| [embedded.md](embedded.md) | any code role when the code drives hardware |

## Precedence

1. The brief's authority rules: what this worker may change, commit, push or post.
2. The repository's own instructions: AGENTS.md, CLAUDE.md, .claude/CLAUDE.md,
   CONTRIBUTING.md and what they point to. Its commands, versions, layout and
   commit style win over anything here.
3. These standards.

When a standard asks for an action the brief does not allow (push, open a PR,
file or link an issue, post a comment), put it in the report as a proposed
follow-up with ready text. Never widen your own authority.

Sources and licenses: [NOTICE.md](NOTICE.md).
