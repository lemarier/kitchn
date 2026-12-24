- The tests hold up better when several cooks run them at once: on macOS
  their fake programs start in milliseconds, not after a queue the whole
  machine shares.
- An end-to-end test whose command never ends fails with the command, the
  machine's load, what still ran and what the command had said.
