- Each GitHub account is signed in once with `kitchn account add github`, in a
  private folder. An agent's pane keeps its account in a login shell, after a
  Rex restart and when reopened, whatever `GH_TOKEN` Rex's server has.
- A project on GitHub starts nothing until its account is named and signed in;
  the refusal says which command fixes it. Run `kitchn setup --rex-resume`
  again so Rex restores agents with their account.
- `kitchn new` no longer asks on the board which of several accounts to use:
  run `kitchn identity set --account <login>`.
- An agent's pushes to a `git@github.com:` remote now go over HTTPS as the
  project's account, not as whoever owns your SSH key.
