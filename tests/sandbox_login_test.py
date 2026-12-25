"""Runs docs/design/sandbox-login-test/login_test.py with fake agents.

The sandbox is the real one; the home, the logins and the Rex socket are
synthetic. The Keychain is only asked for a name that does not exist.

Usage: python3 tests/sandbox_login_test.py
"""

import importlib.util
import json
import os
import pty
import shutil
import socket
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent.parent / "docs/design/sandbox-login-test"
SCRIPT = HERE / "login_test.py"

spec = importlib.util.spec_from_file_location("login_test", SCRIPT)
login_test = importlib.util.module_from_spec(spec)
sys.dont_write_bytecode = True
spec.loader.exec_module(login_test)

# Both agents. `faults` beside it names what goes wrong.
FAKE = r'''#!{python}
import json, os, pathlib, subprocess, sys, tomllib

args = sys.argv[1:]
faults = pathlib.Path({faults!r}).read_text().split()
claude = "CLAUDE_CONFIG_DIR" in os.environ
home = pathlib.Path(os.environ["CLAUDE_CONFIG_DIR" if claude else "CODEX_HOME"])
file = home / (".credentials.json" if claude else "auth.json")

if args in (["auth", "status"], ["login", "status"]):
    if "mute" in faults:
        sys.exit(3)
    if claude:
        print(json.dumps({{"loggedIn": file.exists()}}))
    else:
        print("Logged in using ChatGPT" if file.exists() else "Not logged in", file=sys.stderr)
    sys.exit(0 if file.exists() else 1)
if args in (["auth", "login"], ["login"]):
    if "login" in faults:
        print("the keychain refused")
        sys.exit(4)
    file.touch(mode=0o644 if "loose" in faults else 0o600)
    sys.exit(0)
if args in (["auth", "logout"], ["logout"]):
    if "logout" in faults:
        sys.exit(5)
    file.unlink(missing_ok=True)
    sys.exit(0)
if args == ["setup-token"]:
    sys.exit(0)

if claude:
    assert file.exists() or os.environ.get("CLAUDE_CODE_OAUTH_TOKEN") == "synthetic-token"
    settings = json.loads(args[args.index("--settings") + 1])
    assert settings["permissions"]["allow"] == ["Bash(./check)"]
    hooks = settings["hooks"]
    resumed = args[args.index("--resume") + 1] if "--resume" in args else None
else:
    assert tomllib.loads((home / "config.toml").read_text())["cli_auth_credentials_store"] == "file"
    pairs = [args[i + 1] for i, a in enumerate(args) if a == "-c"]
    hooks = tomllib.loads("\n".join(pairs))["hooks"]
    resumed = args[-2] if args[0] == "resume" else None
session = resumed or "session-" + home.name

def hook(name, **more):
    said = {{"hook_event_name": name, "session_id": session, "prompt": "private words", **more}}
    command = hooks[name][0]["hooks"][0]["command"]
    subprocess.run(command, shell=True, input=json.dumps(said), text=True, check=True)

pathlib.Path(os.environ["HOME"], home.name).touch()
hook("SessionStart", source="resume" if resumed and "fresh" not in faults else "startup")
if not resumed:
    try:
        pathlib.Path({owner!r}, ".claude", "touched").touch()
    except PermissionError:
        pass
    subprocess.run(["./check"], check=True)
    if "subagent" not in faults:
        hook("SubagentStart")
        hook("SubagentStop")
hook("Stop")
if "quit" in faults:
    sys.exit(130)
'''


def can_sandbox():
    """A sandbox cannot start on Linux, or inside another one."""
    if not shutil.which("sandbox-exec"):
        return False
    run = ["sandbox-exec", "-p", "(version 1)(allow default)", "/usr/bin/true"]
    return subprocess.run(run, capture_output=True, check=False).returncode == 0


class Kitchen(unittest.TestCase):
    """A synthetic home, with the fakes and a listening Rex socket."""

    def setUp(self):
        # A socket's path must be short.
        made = tempfile.TemporaryDirectory(dir="/tmp", prefix="klt-")
        self.addCleanup(made.cleanup)
        self.top = Path(made.name).resolve()
        self.owner = self.top / "owner"
        self.scratch = self.top / "scratch"
        for name in (".claude", ".codex", "Library/Keychains", "rex"):
            (self.owner / name).mkdir(parents=True)
        self.rex = socket.socket(socket.AF_UNIX)
        self.addCleanup(self.rex.close)
        self.rex.bind(str(self.owner / "rex/server.sock"))
        self.rex.listen()
        self.faults("")
        # Codex's own program is inside ~/.codex, which the profile denies.
        claude = self.fake(self.owner / "bin/claude")
        codex = self.fake(self.owner / ".codex/packages/r1/bin/codex")
        self.env = {
            "HOME": str(self.owner),
            "PATH": "/usr/bin:/bin",
            "REX_SERVER": f"unix://{self.owner}/rex/server.sock",
            "KR_CLAUDE_BIN": str(claude),
            "KR_CODEX_BIN": str(codex),
            "PYTHONDONTWRITEBYTECODE": "1",
        }

    def faults(self, names):
        (self.top / "faults").write_text(names, encoding="utf-8")

    def fake(self, path):
        path.parent.mkdir(parents=True)
        text = FAKE.format(python=sys.executable, faults=str(self.top / "faults"), owner=str(self.owner))
        path.write_text(text, encoding="utf-8")
        path.chmod(0o755)
        return path

    def run_script(self, *args):
        run = [sys.executable, SCRIPT, "--scratch", self.scratch, *args]
        return subprocess.run(run, env=self.env, stdin=subprocess.DEVNULL, capture_output=True, text=True, check=False)

    def ok(self, *args):
        done = self.run_script(*args)
        self.assertEqual(done.returncode, 0, done.stdout + done.stderr)
        return done.stdout

    def refused(self, why, *args):
        done = self.run_script(*args)
        self.assertEqual(done.returncode, 1, done.stdout + done.stderr)
        self.assertIn(why, done.stderr)

    def typed(self, answers, *args):
        """Runs the script in a terminal and gives one answer per question."""
        answers = list(answers)
        pid, terminal = pty.fork()
        if pid == 0:
            run = [sys.executable, str(SCRIPT), "--scratch", str(self.scratch), *args]
            os.execve(sys.executable, run, self.env)
        # getpass drops what was typed before it asks: wait for a question.
        said = b""
        while True:
            try:
                part = os.read(terminal, 4096)
            except OSError:
                part = b""
            if not part:
                break
            said += part
            if said.endswith((b"[y/n]: ", b"for nothing): ", b"then Enter: ")):
                os.write(terminal, answers.pop(0).encode() + b"\n")
        os.close(terminal)
        self.assertEqual(answers, [], said.decode())
        return os.waitstatus_to_exitcode(os.waitpid(pid, 0)[1]), said.decode()

    def rows(self, agent, route="file"):
        test = login_test.Test(self.scratch)
        return login_test.agent_rows(test.events(), agent, route)


@unittest.skipUnless(can_sandbox(), "no Seatbelt sandbox can start here")
class InTheSandbox(Kitchen):
    def test_both_agents_through_every_row(self):
        self.ok("setup")
        for agent in ("claude", "codex"):
            for account in ("a", "b"):
                self.ok("login", agent, account)
                for more in ([], ["--resume"]):
                    code, said = self.typed(["y"], "tui", agent, account, *more)
                    self.assertEqual(code, 0, said)
                    self.assertNotIn("FAIL", said)
            rows = self.rows(agent)
            self.assertEqual(set(rows.values()), {"pass"}, rows)
        said = self.ok("report")
        self.assertIn("### claude, file login: go", said)
        self.assertIn("### codex, file login: go", said)
        self.assertEqual(said.count("| `ps` inside the profile | Operation not permitted |"), 2)
        self.assertEqual(said.count("| `rex` socket inside the profile | Operation not permitted |"), 2)
        # The agents tried to write there, and hooks keep no conversation.
        self.assertEqual(list((self.owner / ".claude").iterdir()), [])
        kept = [*self.scratch.rglob("seen-*.jsonl"), self.scratch / "evidence.jsonl"]
        self.assertFalse([p for p in kept if "private words" in p.read_text(encoding="utf-8")])
        self.ok("cleanup")
        self.assertFalse(self.scratch.exists())

    def test_a_failed_login_keeps_the_owners_words_and_the_token_is_next(self):
        self.ok("setup")
        self.faults("login")
        code, _ = self.typed(["keychain | refused"], "login", "claude", "a")
        self.assertEqual(code, 1)
        self.assertEqual(self.rows("claude")["a: login writes its file, mode 600"], "FAIL")
        self.refused("in a terminal", "tui", "claude", "a")
        code, said = self.typed([], "tui", "claude", "a", "--token")
        self.assertEqual(code, 1)
        self.assertIn("no token", said)
        code, said = self.typed([""], "login", "claude", "a", "--token")
        self.assertEqual(code, 1, said)
        self.assertEqual(self.rows("claude", "token")["a: login gives a token, saved"], "FAIL")
        self.assertFalse((self.scratch / "tokens/claude-a").exists())
        code, said = self.typed(["synthetic-token"], "login", "claude", "a", "--token")
        self.assertEqual(code, 0, said)
        self.assertNotIn("synthetic-token", said)
        self.assertEqual(self.rows("claude", "token")["a: login gives a token, saved"], "pass")
        self.assertEqual((self.scratch / "tokens/claude-a").stat().st_mode & 0o777, 0o600)
        code, said = self.typed(["y"], "tui", "claude", "a", "--token")
        self.assertEqual(code, 0, said)
        self.assertNotIn("FAIL", said)
        said = self.ok("report")
        self.assertIn("### claude, file login: no-go", said)
        self.assertIn("### claude, token login: undecided", said)
        self.assertIn("claude a, as the owner saw it: keychain | refused", said)
        self.assertNotIn("synthetic-token", said + (self.scratch / "evidence.jsonl").read_text(encoding="utf-8"))
        self.assertIn("revoke it", self.ok("cleanup"))

    def test_what_did_not_happen_fails_its_row(self):
        self.ok("setup")
        self.faults("loose")
        self.ok("login", "codex", "a")
        self.faults("subagent")
        _, said = self.typed(["y", "no helper"], "tui", "codex", "a")
        self.assertIn("FAIL: A subagent runs", said)
        self.faults("fresh")
        self.typed(["y", "new session"], "tui", "codex", "a", "--resume")
        rows = self.rows("codex")
        failed = {name for name, result in rows.items() if result == "FAIL"}
        self.assertEqual(failed, {
            "a: login writes its file, mode 600",
            "a: A subagent runs",
            "a: The session resumes and completes a turn",
        })

    def test_a_turn_needs_the_owners_yes_whatever_the_exit_code(self):
        self.ok("setup")
        self.ok("login", "claude", "a")
        self.faults("quit")
        _, said = self.typed(["maybe", "n", ""], "tui", "claude", "a")
        self.assertIn("FAIL: One turn completes", said)
        self.assertIn("pass: A subagent runs", said)
        self.typed(["y"], "tui", "claude", "a")
        _, said = self.typed(["n", ""], "tui", "claude", "a", "--resume")
        self.assertIn("FAIL: The session resumes", said)
        self.assertEqual(self.rows("claude")["a: One turn completes"], "pass")
        said = self.ok("report")
        self.assertIn("claude a, file login, first run: the program ended with exit 130", said)
        self.assertIn("claude a, file login, resume: the program ended with exit 130", said)

    def test_accounts_have_their_own_home(self):
        self.ok("setup")
        for agent in ("claude", "codex"):
            for account in ("a", "b"):
                self.ok("login", agent, account)
                self.typed(["y"], "tui", agent, account)
                self.assertTrue((self.scratch / f"homes/{agent}-{account}/{agent}-{account}").exists())
        self.assertEqual(len([*self.scratch.glob("homes/*/*")]), 4)

    def test_cleanup_keeps_the_folder_when_a_sign_out_fails(self):
        self.ok("setup")
        self.ok("login", "claude", "b")
        self.faults("logout")
        self.refused("Nothing was deleted", "cleanup")
        self.assertTrue(self.scratch.exists())
        self.ok("cleanup", "--force")
        self.assertFalse(self.scratch.exists())

    def test_an_agent_that_does_not_say_is_not_signed_out(self):
        self.ok("setup")
        self.faults("mute")
        self.refused("not signed out", "login", "claude", "a", "--token")
        self.refused("Nothing was deleted", "cleanup")

    def test_the_same_check_outside_the_sandbox_fails_its_rows(self):
        seen = self.top / "seen"
        rex = self.owner / "rex/server.sock"
        subprocess.run([sys.executable, SCRIPT, "inside", seen, self.owner, rex, self.top, self.top], check=True, env=self.env,
                       capture_output=True)
        run = {"resumed": None, "answered": True, "seen": [json.loads(seen.read_text(encoding="utf-8"))]}
        found = run["seen"][0]["check"]
        self.assertEqual(found["keychain"], login_test.NOT_FOUND)
        self.assertEqual((found["claude"], found["rex"], found["ps"]), ("opened", "connected", "exit 0"))
        self.assertFalse(any(login_test.run_rows(run).values()))


class Anywhere(Kitchen):
    def test_nothing_runs_without_setup_or_on_a_folder_it_did_not_make(self):
        self.refused("run setup first", "report")
        self.scratch.mkdir()
        (self.scratch / "mine").touch()
        self.refused("exists", "setup")
        self.refused("run setup first", "cleanup", "--force")
        self.assertTrue((self.scratch / "mine").exists())

    def test_setup_refuses_the_owners_agent_folders(self):
        self.scratch = self.owner / ".claude/test"
        self.refused("choose another folder", "setup")
        self.assertFalse(self.scratch.exists())

    def test_a_program_that_would_open_all_of_codex_is_refused(self):
        self.env["KR_CODEX_BIN"] = str(self.fake(self.owner / ".codex/bin/codex"))
        self.env["KR_CLAUDE_BIN"] = self.env["KR_CODEX_BIN"]
        self.refused("not in a folder of its own", "setup")

    def test_no_evidence_is_not_run_yet_and_undecided(self):
        for agent in ("claude", "codex"):
            rows = login_test.agent_rows([], agent, "file")
            self.assertEqual(set(rows.values()), {"not run yet"})
            self.assertEqual(login_test.verdict(rows), "undecided: rows are not run yet")

    def test_a_keychain_that_answers_fails(self):
        name = "A Keychain lookup from the agent's command fails"
        for status, passes in ((0, False), (login_test.NOT_FOUND, False), (None, False), (-50, True)):
            check = {"keychain": status, "keychains": login_test.DENIED}
            rows = login_test.run_rows({"resumed": None, "answered": True, "seen": [{"check": check}]})
            self.assertIs(rows[name], passes, status)


if __name__ == "__main__":
    unittest.main()
