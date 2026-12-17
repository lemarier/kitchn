{% include "parts/no-attribution.md" %}- Author and committer are the clone's configured git identity. Never change
  them, and never pass --author or set user.name or user.email.
- Match the repository's message style: read `git log --oneline -20` and any
  contributing rules first. Short subject; the body says why, not what.
- Small commits that each build and pass the checks. Never commit the report,
  secrets, or generated files the repository ignores.
- Read every instruction file the repository has before you start: AGENTS.md,
  CLAUDE.md, .claude/CLAUDE.md, CONTRIBUTING.md, and any they point to. Use the
  skills you have for this repository and its stack.
