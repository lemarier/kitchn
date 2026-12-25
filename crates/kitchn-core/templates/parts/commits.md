{% include "parts/no-attribution.md" %}- Author and committer are the clone's configured git identity. Never change
  them, and never pass --author or set user.name or user.email.
- Commits here are unsigned: kitchn signs them later, outside your tab. Never
  turn signing on, pass -S, or look for a key.
- Messages follow Conventional Commits, whatever older history does:
  `<type>(<optional scope>): <subject>`, with type one of feat, fix, docs,
  test, refactor, perf, build, ci, chore, style, revert. The subject is
  lowercase, imperative, at most 72 characters, no trailing period:
  `fix(programme): refuse a minimum below the profile's`. Issue references
  (#107) go in the body.
{% include "parts/why-body.md" %}{% include "parts/fixup.md" %}- Small commits that each build and pass the checks. Never commit the report,
  secrets, or generated files the repository ignores.
- Read every instruction file the repository has before you start: AGENTS.md,
  CLAUDE.md, .claude/CLAUDE.md, CONTRIBUTING.md, and any they point to. Use the
  skills you have for this repository and its stack.
