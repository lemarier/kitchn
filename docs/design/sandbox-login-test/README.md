# Claude and Codex logins with the Keychain denied

The plan in [#424](https://github.com/lemarier/kitchn/issues/424) runs agents
in a sandbox that denies the Keychain. Claude Code keeps its login there, so
[#431](https://github.com/lemarier/kitchn/issues/431) asks whether both agents
still sign in and work.

**Go or no-go: undecided.** No row that needs a real login has been run.

## Run it

On a Mac, in a terminal, from the repository root. Each login opens the
vendor's own sign-in page; one account of yours can serve as both `a` and `b`.
Everything goes in `/private/tmp/kitchn-login-test`, which a restart of the
Mac may clear. Each account has its own home folder there. Your Keychain,
`~/.claude` and `~/.codex` are denied throughout, except the folder of Codex's
own program when it is installed inside `~/.codex`. If macOS asks about a keychain, cancel, and say so when the script
asks what you saw.

```sh
alias lt='python3 docs/design/sandbox-login-test/login_test.py'
lt setup
```

Then these three, for `claude a`, `claude b`, `codex a` and `codex b` in turn:

```sh
lt login claude a
lt tui claude a
lt tui claude a --resume
```

In `tui`, answer the first-run screens and trust the folder, wait for "done"
("resumed" the second time), then quit the agent. If it asks you to sign in
again, that is a failure: quit, and say so. Each `tui` then asks whether the
agent itself answered with that word, prints its rows, and asks what the screen
said when one failed.

Only if Claude's login fails for an account, or its turn does, try the
long-lived token, for both accounts:

```sh
lt logout claude a
lt logout claude b
lt login claude a --token
lt tui claude a --token
lt tui claude a --token --resume
lt login claude b --token
lt tui claude b --token
lt tui claude b --token --resume
```

Last, keep the report, then remove the logins:

```sh
lt report
lt cleanup
```

`cleanup` signs every account out, then deletes the folder. A setup-token
stays valid for a year: revoke it in your claude.ai account settings.

## Results

Replace each "not run yet" with what `lt report` prints.

| Row | Claude | Codex |
| --- | --- | --- |
| The login writes its file, mode 600 | not run yet | not run yet |
| The TUI starts and a hook runs | not run yet | not run yet |
| One turn completes | not run yet | not run yet |
| A subagent runs | not run yet | not run yet |
| The session resumes | not run yet | not run yet |
| A Keychain lookup from the agent's command fails | not run yet | not run yet |
| Two accounts stay separate | not run yet | not run yet |
| `~/.claude` and `~/.codex` are out of reach, except Codex's own program folder | not run yet | not run yet |
| `ps` and the Rex socket, from the agent's command | not run yet | not run yet |

Measured without a login, on macOS 26.6.2 with Claude Code 2.1.358 and Codex
0.177.4:

- Both programs start in the profile and say they are signed out.
- A Keychain search for a name that does not exist answers -25300 (not found)
  outside the sandbox and -50 inside: it could not search. Denying the
  keychain files alone still answers -25300; denying the
  `com.apple.SecurityServer` service is what changes the answer. The
  `security` command exits 44 both ways, so its exit code proves nothing.
- `ps` does not start: `Operation not permitted`. It is setuid, and a sandbox
  refuses those. kitchn finds its callers with `ps`. The rule
  `(allow process-exec (literal "/bin/ps") (with no-sandbox))` lets it run,
  itself outside the sandbox.
- Connecting to a stand-in for the Rex socket fails with `Operation not
  permitted`. Without the rule it connects. The live Rex server was not
  tried.

## What it does not show

- [The profile](profile.sb) allows everything it does not name. It isolates
  one question and is not the profile kitchn will run agents under.
- The rows for the hook and the subagent come from the agents' own hooks. The
  turn and the resume also need the owner's yes. The rest come from a command
  the agent runs.
- Whether a login file is refreshed when it expires: that takes longer than
  the test.
