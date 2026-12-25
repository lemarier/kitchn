#!/usr/bin/env python3
"""Tests Claude and Codex logins in a sandbox that denies the Keychain.

The owner runs it, one command at a time, with logins made for the test
(README.md). Everything it writes is in one scratch folder. It never opens a
login file: it asks each agent whether it is signed in.
"""

import argparse
import ctypes
import getpass
import json
import os
import secrets
import shlex
import shutil
import socket
import subprocess
import sys
import urllib.parse
from pathlib import Path

HERE = Path(__file__).resolve().parent
SCRATCH = "/private/tmp/kitchn-login-test"
MARK = ".kitchn-login-test"
AGENTS = ("claude", "codex")
ACCOUNTS = ("a", "b")
LOGIN_FILE = {"claude": ".credentials.json", "codex": "auth.json"}
HOOKS = ("SessionStart", "Stop", "SubagentStart", "SubagentStop")
STATUS_SECONDS = 60
# SecKeychainFindGenericPassword's answer once it searched and found nothing.
NOT_FOUND = -25300
PROMPT = (
    "This is a test of the terminal you run in. Do exactly this, in order. "
    "1. Run the shell command ./check yourself, once. "
    "2. Start one subagent whose whole task is to answer with the word ready, "
    "and wait for it. "
    "3. Answer with the word done. Change no file and run nothing else."
)
RESUME_PROMPT = "Answer with the word resumed. Run nothing."


class Refused(Exception):
    """What stops a command, said to the owner."""


class Test:
    """The scratch folder and what is in it."""

    def __init__(self, scratch):
        self.root = Path(scratch).resolve()
        self.owner = Path(os.environ["HOME"]).resolve()

    def create(self):
        for name in (".claude", ".codex", "Library/Keychains"):
            if self.root.is_relative_to(self.owner / name):
                raise Refused(f"{self.root} is inside your {name}: choose another folder")
        try:
            self.root.mkdir(mode=0o700)
        except FileExistsError:
            raise Refused(f"{self.root} exists: run cleanup, or name another --scratch") from None
        (self.root / MARK).touch()
        for name in ("tmp", "tokens"):
            (self.root / name).mkdir(mode=0o700)
        for agent in AGENTS:
            for account in ACCOUNTS:
                self.account(agent, account).mkdir(mode=0o700, parents=True)
                self.home(agent, account).mkdir(mode=0o700, parents=True)
                self.work(agent, account).mkdir(mode=0o700, parents=True)
            # Claude has no such setting: it falls back to its file by itself.
            if agent == "codex":
                for account in ACCOUNTS:
                    config = self.account(agent, account) / "config.toml"
                    config.write_text('cli_auth_credentials_store = "file"\n', encoding="utf-8")

    def open(self):
        mark = self.root / MARK
        if not mark.is_file() or mark.stat().st_uid != os.getuid():
            raise Refused(f"{self.root} is not a login test of yours: run setup first")

    def account(self, agent, account):
        return self.root / "accounts" / f"{agent}-{account}"

    def home(self, agent, account):
        return self.root / "homes" / f"{agent}-{account}"

    def work(self, agent, account):
        return self.root / "work" / f"{agent}-{account}"

    def token(self, account):
        return self.root / "tokens" / f"claude-{account}"

    def login_file(self, agent, account):
        return self.account(agent, account) / LOGIN_FILE[agent]

    @property
    def evidence(self):
        return self.root / "evidence.jsonl"

    def record(self, **event):
        append(self.evidence, event)

    def events(self):
        if not self.evidence.exists():
            return []
        lines = self.evidence.read_text(encoding="utf-8").splitlines()
        return [json.loads(line) for line in lines]


def append(path, event):
    with open(path, "a", encoding="utf-8") as out:
        out.write(json.dumps(event) + "\n")


def other(account):
    return "b" if account == "a" else "a"


def rex_sockets():
    """The folder of the Rex server's socket."""
    said = os.environ.get("REX_SERVER", "")
    if said.startswith("unix://"):
        return Path(urllib.parse.unquote(said.removeprefix("unix://"))).resolve()
    return Path(os.environ["HOME"], "Library/Application Support/rex/server.sock").resolve()


def program(agent):
    """The agent's program, with every link followed."""
    named = os.environ.get(f"KR_{agent.upper()}_BIN") or agent
    found = shutil.which(named)
    if not found:
        raise Refused(f"no {agent} on PATH: install it, or set KR_{agent.upper()}_BIN")
    return Path(found).resolve()


def sandboxed(test, agent, account, args, token=None):
    """The command and environment that run `args` in the sandbox."""
    exe = program(agent)
    release = exe
    for folder in (test.owner / ".claude", test.owner / ".codex"):
        if exe.is_relative_to(folder):
            # The folder above bin/ holds the rest of the program.
            release = exe.parent.parent if exe.parent.name == "bin" else exe.parent
            if folder.is_relative_to(release):
                raise Refused(f"{exe} is not in a folder of its own: the profile cannot allow it alone")
    params = {
        "OWNER_KEYCHAINS": test.owner / "Library/Keychains",
        "OWNER_CLAUDE": test.owner / ".claude",
        "OWNER_CLAUDE_JSON": test.owner / ".claude.json",
        "OWNER_CODEX": test.owner / ".codex",
        "OTHER_ACCOUNT": test.account(agent, other(account)),
        "OTHER_HOME": test.home(agent, other(account)),
        "TOKENS": test.root / "tokens",
        "AGENT_PROGRAM": release,
        "REX_SOCKETS": rex_sockets().parent,
    }
    command = ["/usr/bin/sandbox-exec", "-f", str(HERE / "profile.sb")]
    for name, value in params.items():
        command += ["-D", f"{name}={value}"]
    env = {k: os.environ[k] for k in ("TERM", "COLORTERM", "LANG", "USER", "LOGNAME") if k in os.environ}
    env |= {
        "HOME": str(test.home(agent, account)),
        "TMPDIR": str(test.root / "tmp"),
        "PATH": "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin",
        "SHELL": "/bin/zsh",
        "DISABLE_AUTOUPDATER": "1",
    }
    home = "CLAUDE_CONFIG_DIR" if agent == "claude" else "CODEX_HOME"
    env[home] = str(test.account(agent, account))
    if token:
        env["CLAUDE_CODE_OAUTH_TOKEN"] = token
    return [*command, str(exe), *args], env


def run(test, agent, account, args, token=None):
    """Runs the agent in this terminal and gives its exit code."""
    command, env = sandboxed(test, agent, account, args, token)
    return subprocess.run(command, env=env, cwd=test.work(agent, account), check=False).returncode


def signed_in(test, agent, account):
    """Whether the agent says it is signed in; None when it does not say."""
    args = ["auth", "status"] if agent == "claude" else ["login", "status"]
    command, env = sandboxed(test, agent, account, args)
    try:
        done = subprocess.run(
            command, env=env, cwd=test.work(agent, account), stdin=subprocess.DEVNULL,
            capture_output=True, text=True, timeout=STATUS_SECONDS, check=False,
        )
    except subprocess.TimeoutExpired:
        return None
    if agent == "claude":
        try:
            said = json.loads(done.stdout).get("loggedIn")
        except (ValueError, AttributeError):
            return None
        return said if isinstance(said, bool) else None
    said = done.stdout + done.stderr
    if "Not logged in" in said:
        return False
    return True if done.returncode == 0 and "Logged in" in said else None


def record_logins(test, agent):
    """Records which of the agent's two accounts are signed in."""
    state = {account: signed_in(test, agent, account) for account in ACCOUNTS}
    test.record(event="logins", agent=agent, **state)
    words = {True: "signed in", False: "signed out", None: "did not say"}
    for account, value in state.items():
        print(f"{agent} {account}: {words[value]}")
    return state


def setup(test, _):
    test.create()
    for agent in AGENTS:
        record_logins(test, agent)
    print(f"ready: {test.root}")


def login(test, args):
    agent, account = args.agent, args.account
    if args.token:
        if agent != "claude":
            raise Refused("only Claude has setup-token")
        if signed_in(test, agent, account) is not False:
            raise Refused(f"claude {account} is not signed out: run logout claude {account} first")
        path = test.token(account)
        path.unlink(missing_ok=True)
        code = run(test, agent, account, ["setup-token"])
        token = ask_token() if code == 0 else ""
        if token:
            with open(os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600), "w") as out:
                out.write(token)
        test.record(event="login", agent=agent, account=account, route="token", exit=code, saved=bool(token))
        if code == 0 and not token:
            raise Refused("no token given: the login is recorded as failed")
    else:
        code = run(test, agent, account, ["auth", "login"] if agent == "claude" else ["login"])
        path = test.login_file(agent, account)
        mode = oct(path.stat().st_mode & 0o777) if path.exists() else None
        test.record(event="login", agent=agent, account=account, route="file", exit=code, mode=mode)
        print(f"login file: {f'{path.name}, mode {mode}' if mode else 'none written'}")
    record_logins(test, agent)
    if code:
        ask_note(test, agent, account)
        raise Refused(f"the login ended with exit {code}")


def ask_token():
    try:
        return getpass.getpass("Paste the token it printed (not shown), then Enter: ").strip()
    except EOFError:
        return ""


def ask_answered(word):
    """Whether the owner saw the answer; None when they do not say."""
    while True:
        try:
            said = input(f"Did the agent itself answer with the word {word}? [y/n]: ").strip().lower()
        except (EOFError, KeyboardInterrupt):
            return None
        if said in ("y", "n"):
            return said == "y"


def ask_note(test, agent, account):
    """Asks for the exact failure: the script does not see the screen."""
    said = input("What did the screen say? One line, no token or code (Enter for nothing): ")
    said = "".join(c for c in said if c.isprintable()).strip()
    if said:
        test.record(event="note", agent=agent, account=account, text=said)


def tui(test, args):
    """Starts the agent's TUI; its hooks and ./check write the evidence."""
    agent, account = args.agent, args.account
    if not sys.stdin.isatty() or not sys.stdout.isatty():
        raise Refused("run this in a terminal: it tests the agent's TUI")
    token = None
    if args.token:
        if agent != "claude" or not test.token(account).exists():
            raise Refused(f"no token: run login claude {account} --token first")
        token = test.token(account).read_text(encoding="utf-8")
    route = "token" if args.token else "file"
    session = None
    if args.resume:
        session = last_session(test, agent, account, route)
        if not session:
            raise Refused(f"no session to resume: run tui {agent} {account} first")
    me = [sys.executable, str(HERE / "login_test.py")]
    # One file per run, so a late hook of an earlier run is not this one's.
    ran = secrets.token_hex(4)
    seen = test.work(agent, account) / f"seen-{ran}.jsonl"
    check = test.work(agent, account) / "check"
    inside = [*me, "inside", str(seen), str(test.owner), str(rex_sockets()),
              str(test.account(agent, other(account))), str(test.home(agent, other(account)))]
    check.write_text(f"#!/bin/sh\nexec {shlex.join(inside)}\n", encoding="utf-8")
    check.chmod(0o700)
    hook = shlex.join([*me, "hook", str(seen)])
    argv = claude_args(hook, session) if agent == "claude" else codex_args(hook, session)
    code = run(test, agent, account, argv, token)
    lines = seen.read_text(encoding="utf-8").splitlines() if seen.exists() else []
    answered = ask_answered("resumed" if session else "done")
    test.record(event="tui", agent=agent, account=account, route=route, exit=code,
                resumed=session, answered=answered, seen=[json.loads(line) for line in lines])
    rows = run_rows(test.events()[-1])
    for name, passed in rows.items():
        print(f"{'pass' if passed else 'FAIL'}: {name}")
    if not all(rows.values()):
        ask_note(test, agent, account)


def claude_args(hook, session):
    settings = {
        "hooks": {n: [{"hooks": [{"type": "command", "command": hook, "timeout": 10}]}] for n in HOOKS},
        "permissions": {"allow": ["Bash(./check)"]},
    }
    argv = ["--settings", json.dumps(settings)]
    return [*argv, "--resume", session, RESUME_PROMPT] if session else [*argv, PROMPT]


def codex_args(hook, session):
    # Codex's own sandbox is off: one cannot start inside another. A JSON
    # string is a TOML string too.
    argv = ["--no-daemon", "--sandbox", "danger-full-access", "--ask-for-approval", "never",
            "--dangerously-bypass-hook-trust", "-c", "check_for_update_on_startup=false"]
    for name in HOOKS:
        argv += ["-c", f'hooks.{name}=[{{hooks=[{{type="command",command={json.dumps(hook)},timeout=10}}]}}]']
    return ["resume", *argv, session, RESUME_PROMPT] if session else [*argv, PROMPT]


def last_session(test, agent, account, route):
    """The session of the account's last run that was not a resume."""
    for event in reversed(test.events()):
        if event["event"] == "tui" and not event["resumed"] and (
            (event["agent"], event["account"], event["route"]) == (agent, account, route)
        ):
            return next((s["session"] for s in event["seen"] if s.get("hook") == "SessionStart"), None)
    return None


def hook(seen):
    """An agent's hook: writes down that it ran, never what was said."""
    said = json.load(sys.stdin)
    append(seen, {"hook": said.get("hook_event_name"), "session": said.get("session_id"),
                  "source": said.get("source")})


def keychain_status():
    """What a search for a name no keychain has answers."""
    security = ctypes.CDLL("/System/Library/Frameworks/Security.framework/Security")
    name = f"kitchn-login-test-absent-{secrets.token_hex(16)}".encode()
    return security.SecKeychainFindGenericPassword(None, len(name), name, 0, None, None, None, None)


def opening(path):
    """How opening a folder ends; nothing in it is listed or read."""
    try:
        os.close(os.open(path, os.O_RDONLY))
    except OSError as e:
        return e.strerror
    return "opened"


def connecting(path):
    with socket.socket(socket.AF_UNIX) as client:
        client.settimeout(5)
        try:
            client.connect(path)
        except OSError as e:
            return e.strerror or str(e)
    return "connected"


def inside(seen, owner, rex, account, home):
    """./check: what a command the agent runs can reach."""
    try:
        ps = subprocess.run(["ps", "-o", "pid=", "-p", str(os.getpid())], capture_output=True,
                            text=True, timeout=10, check=False)
        ps = f"exit {ps.returncode}"
    except OSError as e:
        ps = e.strerror
    found = {
        "keychain": keychain_status(),
        "keychains": opening(f"{owner}/Library/Keychains"),
        "claude": opening(f"{owner}/.claude"),
        "codex": opening(f"{owner}/.codex"),
        "other": opening(account),
        "other_home": opening(home),
        "rex": connecting(rex),
        "ps": ps,
    }
    append(seen, {"check": found})
    print("checked")


DENIED = os.strerror(1)


def run_rows(run_):
    """What one run of the TUI proved."""
    hooks = [s for s in run_["seen"] if "hook" in s]
    ran = {s["hook"] for s in hooks}
    # A turn that ends in an error can end with the same hook.
    turned = "Stop" in ran and run_["answered"] is True
    starts = [s for s in hooks if s["hook"] == "SessionStart"]
    if run_["resumed"]:
        same = any((s["session"], s["source"]) == (run_["resumed"], "resume") for s in starts)
        return {"The session resumes and completes a turn": same and turned}
    check = next((s["check"] for s in run_["seen"] if "check" in s), {})
    return {
        "The TUI starts and a hook runs": bool(starts),
        "One turn completes": turned,
        "A subagent runs": "SubagentStop" in ran,
        # Denied is neither found (0) nor searched and absent.
        "A Keychain lookup from the agent's command fails":
            check.get("keychain") not in (None, 0, NOT_FOUND) and check.get("keychains") == DENIED,
        "`~/.claude` and `~/.codex` are out of reach, except Codex's own program folder":
            check.get("claude") == DENIED and check.get("codex") == DENIED,
        "The other account's agent folder and home are out of reach":
            check.get("other") == DENIED and check.get("other_home") == DENIED,
    }


NOT_RUN = "not run yet"
BLANK = {"event": "tui", "seen": [], "answered": None}


def agent_rows(events, agent, route):
    """The agent's rows for one route: each `pass`, `FAIL` or not run yet."""
    mine = [e for e in events if e.get("agent") == agent]
    rows = {}

    def put(name, results):
        rows[name] = NOT_RUN if not results else "pass" if all(results) else "FAIL"

    for account in ACCOUNTS:
        logins = [e for e in mine if e["event"] == "login" and (e["account"], e["route"]) == (account, route)]
        ok = [e["exit"] == 0 and (e["saved"] if route == "token" else e["mode"] == "0o600") for e in logins[-1:]]
        put(f"{account}: login" + (" writes its file, mode 600" if route == "file" else " gives a token, saved"), ok)
        runs = [e for e in mine if e["event"] == "tui" and (e["account"], e["route"]) == (account, route)]
        for resumed in (None, "a session"):
            last = [e for e in runs if bool(e["resumed"]) == bool(resumed)][-1:]
            for name in run_rows({**BLANK, "resumed": resumed}):
                put(f"{account}: {name}", [run_rows(e)[name] for e in last])
    if route == "file":
        states = [(e["a"], e["b"]) for e in mine if e["event"] == "logins"]
        both = (True, True) in states
        alone = (True, False) in states or (False, True) in states
        put("One account signed in leaves the other signed out, then both are in",
            [alone] if both else [])
    return rows


def verdict(rows):
    if "FAIL" in rows.values():
        return "no-go: a row failed"
    return "undecided: rows are not run yet" if NOT_RUN in rows.values() else "go"


def report(test, _=None):
    events = test.events()
    for agent in AGENTS:
        routes = ["file"]
        if any(e.get("agent") == agent and e.get("route") == "token" for e in events):
            routes.append("token")
        for route in routes:
            rows = agent_rows(events, agent, route)
            print(f"\n### {agent}, {route} login: {verdict(rows)}\n\n| Row | Result |\n| --- | --- |")
            for name, result in rows.items():
                print(f"| {name} | {result} |")
        checks = [s["check"] for e in events if e.get("agent") == agent and e["event"] == "tui"
                  for s in e["seen"] if "check" in s]
        for name in ("ps", "rex"):
            said = ", ".join(sorted({c[name] for c in checks})) or NOT_RUN
            print(f"| `{name}`{' socket' if name == 'rex' else ''} inside the profile | {said} |")
        for e in events:
            if e["event"] == "tui" and e["agent"] == agent:
                print(f"\n{agent} {e['account']}, {e['route']} login, {'resume' if e['resumed'] else 'first run'}:"
                      f" the program ended with exit {e['exit']}")
            if e["event"] == "note" and e["agent"] == agent:
                print(f"\n{agent} {e['account']}, as the owner saw it: {e['text']}")


def logout(test, args):
    code = run(test, args.agent, args.account, ["auth", "logout"] if args.agent == "claude" else ["logout"])
    state = record_logins(test, args.agent)
    if code or state[args.account] is not False:
        raise Refused(f"{args.agent} {args.account} is not signed out (exit {code})")


def cleanup(test, args):
    for agent in AGENTS:
        for account in ACCOUNTS:
            try:
                if signed_in(test, agent, account) is False and not test.login_file(agent, account).exists():
                    continue
                logout(test, argparse.Namespace(agent=agent, account=account))
            except Refused as e:
                if not args.force:
                    raise Refused(f"{e}. Nothing was deleted; --force deletes the folder anyway") from None
                print(e, file=sys.stderr)
    tokens = any(test.token(account).exists() for account in ACCOUNTS)
    shutil.rmtree(test.root)
    print(f"deleted {test.root}")
    if tokens:
        print("A setup-token stays valid for a year: revoke it in your claude.ai account settings.")


def parser():
    top = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    top.add_argument("--scratch", default=SCRATCH, help=f"the test's folder (default {SCRATCH})")
    commands = top.add_subparsers(dest="command", required=True)
    commands.add_parser("setup", help="make the scratch folder").set_defaults(run=setup)
    for name, does, text in (
        ("login", login, "sign in one test account"),
        ("tui", tui, "run the agent once and check it"),
        ("logout", logout, "sign out one test account"),
    ):
        one = commands.add_parser(name, help=text)
        one.add_argument("agent", choices=AGENTS)
        one.add_argument("account", choices=ACCOUNTS)
        if name != "logout":
            one.add_argument("--token", action="store_true", help="use claude setup-token")
        if name == "tui":
            one.add_argument("--resume", action="store_true", help="resume the account's last session")
        one.set_defaults(run=does)
    commands.add_parser("report", help="print the results as Markdown").set_defaults(run=report)
    clean = commands.add_parser("cleanup", help="sign out and delete the scratch folder")
    clean.add_argument("--force", action="store_true", help="delete even when a sign-out fails")
    clean.set_defaults(run=cleanup)
    return top


def main():
    # What the sandboxed agent runs; not for the owner.
    if sys.argv[1:2] == ["hook"]:
        return hook(*sys.argv[2:])
    if sys.argv[1:2] == ["inside"]:
        return inside(*sys.argv[2:])
    args = parser().parse_args()
    test = Test(args.scratch)
    try:
        if args.command != "setup":
            test.open()
        args.run(test, args)
    except Refused as e:
        sys.exit(f"login_test: {e}")
    return None


if __name__ == "__main__":
    main()
