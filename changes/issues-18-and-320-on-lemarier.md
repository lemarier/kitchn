- `kitchn update` installs the latest release, checked against its checksum;
  `--check` only says whether there is one. A source build says how to update
  it instead. Cooks can only use `--check`.
- After an install, each project's board and the watcher restart on the new
  kitchn by themselves, in a pass that starts within a minute (at once with
  `kitchn update` and `just install`).
