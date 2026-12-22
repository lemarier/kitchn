- One identity per project: the gh account that can push to it and who its
  commits are by. `kitchn new` infers it; `kitchn identity` shows, sets, checks.
- Commits are signed as the project: kitchn keeps your signing key when
  GitHub would verify it for the identity's email, else asks on the board.
  A push is refused for a commit not signed that way.
