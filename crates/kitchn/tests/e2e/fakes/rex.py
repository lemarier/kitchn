#!/usr/bin/env python3
"""A fake `rex` for kitchn's end-to-end tests.

It keeps sessions, windows and panes (blocks) in `state.json` next to it,
logs every call to `calls.jsonl`, and runs each pane's command as a real
detached process whose output is the pane's screen (`panes/<n>/screen`).
Text sent to a pane is appended to `panes/<n>/input`. A pane's program
status is read from the OSC 7501 records on its screen, as Rex does.

A pane whose command has a word listed in `tty` runs it on a terminal of
its own (a pty a terminal process holds), as Rex does: the command is the
pane's process, and the tests type into it through the pane's `tty-in`.

A pane whose command has a word listed in `norun` (default: `board`, a
TUI that needs a terminal) does not run its program: a stand-in process
runs in its place. A board's stand-in does what kitchn's board does to
identify itself: every two seconds it writes `boards/<project>/<pane id>.json`
under `KR_HOME` with its pane, its launch's `KR_BOARD_NONCE`, its pid and
the kitchn binary it stands for, as that file was when it started.
When a word of the command is listed in `quits` (next to it), the
stand-in writes that once and exits, as a board that fails at once. A
stand-in also ends once the test process is gone.

`fake-restore <block>` (the tests' own call) stops a pane's process and
leaves it a login shell, as Rex restores a pane after a restart.

`fake-serve` (the tests' own too) runs inside a sous-chef's agent and a
board's stand-in, as their child: each request the test writes to the
pane's `run/<n>.json` (`argv`, `cwd`, `env` over the pane's, `unset`) runs
as its child in turn, so the command has a parent process started in that
pane, and what it did goes to `run/<n>.out.json`.

`capture --format=vt` gives the screen as its program drew it, any other
`capture` without its escape codes.

Enter in a pane whose screen ends in an agent's prompt starts a turn, as
in a real agent: `kitchn hook prompt` runs with the pane's environment. A
file `no-turns` (next to this one) stops that: an agent that takes nothing.
Keys are appended to `panes/<n>/keys` by name.

As Rex, it speaks for one server a call: `-S <server>`, else `REX_SERVER`,
else its default one. Sessions and panes belong to the server they opened
on, and any other server says "not found" of them. A pane gets the
environment of its server (`pane-env.json`), which is not told its own
address, plus its `--env`. A server listed in `stopped` answers nothing
(exit 4).

Calls whose words start with a line of `refuse` (next to it) exit 1, as a
Rex that refuses them would. Calls whose words start with a line of
`unanswered` exit 0 and print nothing, doing nothing: a Rex whose answer
was lost, so kitchn cannot tell whether a pane opened. Those of `lost` do
what they say but print nothing. Anything it does not
know exits 2 and says so.
"""

import base64
import fcntl
import json
import os
import re
import signal
import subprocess
import sys
import time
import traceback

HERE = os.path.dirname(os.path.abspath(__file__))
STATE = os.path.join(HERE, "state.json")
CALLS = os.path.join(HERE, "calls.jsonl")
PANES = os.path.join(HERE, "panes")
DEFAULT_SERVER = "unix:///default/rex.sock"
SERVER = os.environ.get("REX_SERVER") or DEFAULT_SERVER
OSC = re.compile(r"\x1b\]7501;([^\x1b\x07]*)(?:\x1b\\|\x07)")
ESCAPES = re.compile(r"\x1b\][^\x1b\x07]*(?:\x1b\\|\x07)|\x1b\[[0-9;?]*[A-Za-z]")


class Exit(Exception):
    def __init__(self, code, out="", err=""):
        super().__init__(code)
        self.code, self.out, self.err = code, out, err


def load():
    try:
        with open(STATE) as f:
            return json.load(f)
    except FileNotFoundError:
        return {"next": 1, "sessions": [], "windows": [], "blocks": []}


def save(state):
    tmp = STATE + ".tmp"
    with open(tmp, "w") as f:
        json.dump(state, f, indent=1)
    os.replace(tmp, STATE)


def here(row):
    """Whether a session or pane is on the server this call speaks to."""
    return row.get("server", DEFAULT_SERVER) == SERVER


def fresh(state, kind):
    n = state["next"]
    state["next"] = n + 1
    return f"{kind}:e2e-{n}"


def option(args, name):
    """The first value after `name` (or in `name=value`), and args without it."""
    rest, value, i = [], None, 0
    while i < len(args):
        a = args[i]
        if a == "--":
            rest.extend(args[i:])
            break
        if value is not None:
            rest.append(a)
            i += 1
            continue
        if a == name and i + 1 < len(args):
            value = args[i + 1]
            i += 2
            continue
        if a.startswith(name + "="):
            value = a[len(name) + 1 :]
            i += 1
            continue
        rest.append(a)
        i += 1
    return value, rest


def options(args, name):
    """Every value of a repeated option, and args without them."""
    values = []
    while True:
        value, args = option(args, name)
        if value is None:
            return values, args
        values.append(value)


def session_of(state, target):
    if target is None:
        raise Exit(2, err="fake rex: no -s target")
    for s in filter(here, state["sessions"]):
        if target in (s["session_id"], s["label"]):
            return s["session_id"]
    for w in filter(here, state["windows"]):
        if w["window_id"] == target:
            return w["session_id"]
    for b in filter(here, state["blocks"]):
        if b["block_id"] == target:
            return b["session_id"]
    raise Exit(3, err=f"session target not found: {target}")


def block(state, target):
    for b in filter(here, state["blocks"]):
        if b["block_id"] == target:
            return b
    raise Exit(3, err=f"block target not found: {target}")


def alive(pid):
    """Whether the pane's process runs (a reaped or zombie one does not)."""
    if not pid:
        return False
    try:
        if os.waitpid(pid, os.WNOHANG) != (0, 0):
            return False
    except ChildProcessError:
        pass
    try:
        os.kill(pid, 0)
    except OSError:
        return False
    state = subprocess.run(["ps", "-o", "stat=", "-p", str(pid)], capture_output=True, text=True)
    return not state.stdout.strip().startswith("Z")


def pane_env():
    with open(os.path.join(HERE, "pane-env.json")) as f:
        return json.load(f)


def launch(state, session, window, label, args):
    """Opens a pane running the command after `--` in `args`."""
    cwd, args = option(args, "-c")
    envs, args = options(args, "--env")
    _, args = option(args, "--focus")
    if "--" not in args:
        raise Exit(2, err="fake rex: no command after --")
    command = args[args.index("--") + 1 :]
    block_id = fresh(state, "block")
    pane_dir = os.path.join(PANES, block_id.split(":", 1)[1])
    os.makedirs(pane_dir, exist_ok=True)
    screen = os.path.join(pane_dir, "screen")
    open(os.path.join(pane_dir, "input"), "a").close()
    open(screen, "a").close()
    env = pane_env()
    for pair in envs:
        k, _, v = pair.partition("=")
        env[k] = v
    env.update(REX_BLOCK=block_id, REX_SESSION=session, FAKE_REX_PANE=pane_dir)
    with open(os.path.join(pane_dir, "command.json"), "w") as f:
        json.dump({"command": command, "cwd": cwd, "env": env}, f, indent=1)
    if set(command) & ttys():
        pid = in_terminal(command, env, cwd, pane_dir)
    elif set(command) & norun():
        pid = standin(program_words(command), env, cwd, quit=bool(set(command) & quits()))
    else:
        with open(screen, "ab") as out:
            pid = subprocess.Popen(
                command,
                cwd=cwd,
                env=env,
                stdin=subprocess.DEVNULL,
                stdout=out,
                stderr=out,
                start_new_session=True,
            ).pid
    state["blocks"].append(
        {
            "block_id": block_id,
            "server": SERVER,
            "session_id": session,
            "window_id": window,
            "label": label,
            "cwd": cwd,
            "pid": pid,
            "dir": pane_dir,
        }
    )
    return block_id


def program_words(words):
    """The words of the program a pane command runs: from the one kitchn's
    launcher (`kitchn tab-exec … --`) execs, else all of them."""
    if "tab-exec" in words:
        rest = words[words.index("tab-exec") + 1 :]
        if "--" in rest:
            return rest[rest.index("--") + 1 :]
    return words


STANDIN = """
import json, os, subprocess, sys, time
words, quit = sys.argv[2:], sys.argv[1] == "quit"
home, block, nonce = (os.environ.get(k) for k in ("KR_HOME", "REX_BLOCK", "KR_BOARD_NONCE"))
project = words[words.index("board") + 1] if "board" in words[:-1] else None
if project and not quit:
    # Runs what the test asks a board to run (`fake-serve`).
    subprocess.Popen([os.environ["FAKE_REX_SERVE"], "fake-serve"], cwd=os.path.dirname(os.environ["FAKE_REX_SERVE"]),
                     stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
s = os.stat(words[0])
modified = [s.st_mtime_ns // 10**9, s.st_mtime_ns % 10**9]
build = {"exe": words[0], "file": {"inode": s.st_ino, "size": s.st_size, "modified": modified}}
def harness_runs():
    try:
        os.kill(int(os.environ["E2E_HARNESS_PID"]), 0)
    except ProcessLookupError:
        return False
    return True
while harness_runs():
    if home and block and nonce and project:
        # Owner-only, as kitchn writes its home.
        for d in (os.path.join(home, "boards"), os.path.join(home, "boards", project)):
            os.makedirs(d, mode=0o700, exist_ok=True)
            os.chmod(d, 0o700)
        path = os.path.join(home, "boards", project, block.split(":", 1)[1] + ".json")
        fd = os.open(path + ".tmp", os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
        with os.fdopen(fd, "w") as f:
            json.dump({"block": block, "nonce": nonce, "pid": os.getpid(), "at": int(time.time()), "build": build}, f)
        os.replace(path + ".tmp", path)
    if quit:
        # Its exit code, as Rex keeps a pane's last exit.
        pane = os.environ.get("FAKE_REX_PANE")
        if pane:
            with open(os.path.join(pane, "exit"), "w") as f:
                f.write("1")
        break
    time.sleep(2)
"""


def standin(words, env, cwd, quit=False):
    """A process in place of `words`' program; a board's identifies itself
    as kitchn's does."""
    return subprocess.Popen(
        [sys.executable, "-c", STANDIN, "quit" if quit else "stay", *words],
        cwd=cwd if cwd and os.path.isdir(cwd) else None,
        env={**env, "FAKE_REX_SERVE": os.path.join(HERE, "rex")},
        stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        start_new_session=True,
    ).pid


TERMINAL = """
import fcntl, os, pty, select, signal, struct, sys, termios
pane, command = sys.argv[1], sys.argv[2:]
pid, tty = pty.fork()
if pid == 0:
    os.environ["TERM"] = "xterm-256color"
    os.execvp(command[0], command)
fcntl.ioctl(tty, termios.TIOCSWINSZ, struct.pack("HHHH", 60, 220, 0, 0))
os.kill(pid, signal.SIGWINCH)
with open(os.path.join(pane, "pid.tmp"), "w") as f:
    f.write(str(pid))
os.replace(os.path.join(pane, "pid.tmp"), os.path.join(pane, "pid"))
def harness_runs():
    try:
        os.kill(int(os.environ["E2E_HARNESS_PID"]), 0)
    except ProcessLookupError:
        return False
    return True
typed, sent = os.path.join(pane, "tty-in"), 0
with open(os.path.join(pane, "screen"), "ab") as screen:
    while harness_runs():
        if select.select([tty], [], [], 0.05)[0]:
            try:
                got = os.read(tty, 65536)
            except OSError:  # Its program ended.
                break
            if not got:
                break
            screen.write(got)
            screen.flush()
        try:
            with open(typed, "rb") as f:
                keys = f.read()
        except FileNotFoundError:
            keys = b""
        if len(keys) > sent:
            os.write(tty, keys[sent:])
            sent = len(keys)
try:
    os.kill(pid, signal.SIGKILL)
except ProcessLookupError:
    pass
os.close(tty)
os.waitpid(pid, 0)
"""


def in_terminal(command, env, cwd, pane_dir):
    """Runs `command` as the program of a pane with a terminal, as Rex does:
    a terminal process (`TERMINAL`) holds the pty, and the pane's process is
    the command itself. Keys appended to the pane's `tty-in` are typed into
    it; what it draws goes to `screen`."""
    subprocess.Popen(
        [sys.executable, "-c", TERMINAL, pane_dir, *command],
        cwd=cwd if cwd and os.path.isdir(cwd) else None,
        env=env,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        start_new_session=True,
    )
    path = os.path.join(pane_dir, "pid")
    until = time.monotonic() + 30
    while not os.path.exists(path) and time.monotonic() < until:
        time.sleep(0.02)
    with open(path) as f:
        return int(f.read())


def ttys():
    """Words that make a pane's command run in a terminal (`tty`, next to
    this file): none unless a test lists one."""
    try:
        with open(os.path.join(HERE, "tty")) as f:
            return {l.strip() for l in f if l.strip()}
    except FileNotFoundError:
        return set()


def norun():
    try:
        with open(os.path.join(HERE, "norun")) as f:
            return {l.strip() for l in f if l.strip()}
    except FileNotFoundError:
        return {"board"}


def records(b):
    """The pane's program status: the last OSC 7501 record of each reporter.
    A restored pane keeps its old screen and none of its records, as in Rex."""
    if b.get("shell"):
        return []
    try:
        with open(os.path.join(b["dir"], "screen"), "rb") as f:
            text = f.read().decode("utf-8", "replace")
    except FileNotFoundError:
        text = ""
    latest = {}
    for m in OSC.finditer(text):
        fields = dict(p.partition("=")[::2] for p in m.group(1).split(":") if p)
        rec = {"state": fields.get("state", "")}
        if fields.get("id"):
            rec["id"] = fields["id"]
        if fields.get("kind"):
            rec["kind"] = fields["kind"]
        if fields.get("msg"):
            try:
                rec["msg"] = base64.b64decode(fields["msg"]).decode()
            except ValueError:
                rec["msg"] = fields["msg"]
        latest[rec.get("id")] = rec
    return list(latest.values())


def process(b):
    """The pane's processes, shaped as Rex's `process` method answers;
    `pid` and `running` are the fake's own."""
    shell = {"pid": 1, "user_id": 0, "name": "login"}, {"pid": 2, "user_id": 0, "name": "zsh", "argv0": "-zsh"}
    if b.get("shell") and not (b["pid"] and alive(b["pid"])):
        return {"last_exit": None, "child": shell[0], "foreground": shell[1], "pid": 0, "running": False}
    if alive(b["pid"]):
        comm = subprocess.run(["ps", "-o", "comm=", "-p", str(b["pid"])], capture_output=True, text=True)
        fg = {"pid": b["pid"], "user_id": 0, "name": os.path.basename(comm.stdout.strip()) or "?"}
        return {"last_exit": None, "child": fg, "foreground": fg, "pid": b["pid"], "running": True}
    # As Rex: the last exit once the program ended. An ended program that
    # left no exit code says nothing.
    last_exit = None
    try:
        with open(os.path.join(b["dir"], "exit")) as f:
            last_exit = {"exit_code": int(f.read().strip() or 0)}
    except (FileNotFoundError, ValueError):
        pass
    return {"last_exit": last_exit, "child": None, "foreground": None, "pid": b["pid"], "running": False}


def start_turn(b):
    """Runs the prompt hook of the agent at its prompt in `b`, detached:
    the hook may call rex, whose lock this call holds."""
    if os.path.exists(os.path.join(HERE, "no-turns")):
        return
    with open(os.path.join(b["dir"], "screen"), "rb") as f:
        screen = ESCAPES.sub("", f.read().decode("utf-8", "replace"))
    lines = [l for l in screen.splitlines() if l.strip()]
    if not any(l.startswith(("❯", "›")) for l in lines[-4:]):
        return
    with open(os.path.join(b["dir"], "command.json")) as f:
        launched = json.load(f)
    env = launched["env"]
    kitchn = env.get("E2E_KITCHN")
    if not kitchn or not env.get("KR_TASK"):
        return
    hook = subprocess.Popen(
        [kitchn, "hook", "prompt"],
        env=env,
        stdin=subprocess.PIPE,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        start_new_session=True,
    )
    hook.stdin.write(b'{"hook_event_name":"UserPromptSubmit"}')
    hook.stdin.close()


def quits():
    try:
        with open(os.path.join(HERE, "quits")) as f:
            return {l.strip() for l in f if l.strip()}
    except FileNotFoundError:
        return set()


def close(b):
    if not b["pid"]:
        return
    try:
        os.killpg(b["pid"], signal.SIGTERM)
    except (ProcessLookupError, PermissionError):
        pass


def listed(name, argv):
    try:
        with open(os.path.join(HERE, name)) as f:
            lines = [l.strip() for l in f if l.strip()]
    except FileNotFoundError:
        return False
    words = " ".join(argv)
    return any(words.startswith(l) for l in lines)


def layer(blocks):
    """A tab's panes as Rex lays them out, no app showing them: none is owned."""
    root = {}
    places = {}
    for b in blocks:
        split = b.get("split", {})
        leaf = {"block_id": b["block_id"]}
        at = places.get(split.get("anchor"), root)
        if at:
            old = dict(at)
            at.clear()
            first, share = split.get("first", False), split.get("share", 0.5)
            before, after = (leaf, old) if first else (old, leaf)
            at["split"] = {"ratio": share if first else 1 - share, "before": before, "after": after}
            if "block_id" in old:
                places[old["block_id"]] = old
        else:
            at.update(leaf)
            leaf = at
        places[b["block_id"]] = leaf
    return {"layout": root, "blocks": [{"block_id": b["block_id"]} for b in blocks]}


def refused(argv):
    return listed("refuse", argv)


def run(state, argv):
    if refused(argv):
        raise Exit(1, err="fake rex: refused")
    if listed("unanswered", argv):
        raise Exit(0)
    if listed("stopped", [SERVER]):
        raise Exit(4, err=f"no Rex server is running at {SERVER}")
    if argv == ["whoami", "--json"]:
        return {"endpoint": SERVER}
    cmd, args = argv[:1], argv[1:]
    s, args = option(args, "-s")
    if cmd == ["session"] and args[:1] in (["list"], ["ls"]):
        return {"sessions": [dict(x) for x in filter(here, state["sessions"])]}
    if cmd == ["new"]:
        title, args = option(args[1:], "--window")
        session = {"session_id": fresh(state, "session"), "label": argv[1], "server": SERVER}
        state["sessions"].append(session)
        window = {"window_id": fresh(state, "window"), "label": title or argv[1]}
        window.update(session_id=session["session_id"], server=SERVER)
        state["windows"].append(window)
        b = launch(state, session["session_id"], window["window_id"], "", args)
        return {
            "session_id": session["session_id"],
            "initial_windows": [{"window_id": window["window_id"], "block_ids": [b]}],
        }
    if cmd == ["session"] and args[:1] == ["inspect"]:
        session = block(state, args[1])["session_id"]
        windows = [w["window_id"] for w in state["windows"] if w["session_id"] == session]
        return {
            "session_id": session,
            "active_window_id": windows[0],
            "windows": [
                {"window_id": w, "layers": [layer([b for b in state["blocks"] if b["window_id"] == w])]}
                for w in windows
            ],
        }
    if cmd == ["window"] and args[:1] == ["new"]:
        session = session_of(state, s)
        window = {"window_id": fresh(state, "window"), "label": args[1]}
        window.update(session_id=session, server=SERVER)
        state["windows"].append(window)
        b = launch(state, session, window["window_id"], "", args[2:])
        return {"window_id": window["window_id"], "block_ids": [b]}
    if cmd == ["window"] and args[:1] == ["ls"]:
        session = session_of(state, s)
        return {
            "windows": [
                {"window_id": w["window_id"], "label": w["label"]}
                for w in state["windows"]
                if w["session_id"] == session
            ]
        }
    if cmd == ["split"]:
        anchor, args = option(args, "-b")
        label, args = option(args, "--label")
        side, args = option(args, "--split")
        ratio, args = option(args, "--ratio")
        a = block(state, anchor)
        b = launch(state, a["session_id"], a["window_id"], label or "", args)
        block(state, b)["split"] = {
            "anchor": a["block_id"],
            "first": side in ("above", "left"),
            "share": int(ratio or 50) / 100,
        }
        return {"block_ids": [b]}
    if cmd == ["block"] and args[:1] == ["ls"]:
        session = session_of(state, s)
        return {
            "blocks": [
                {"block_id": b["block_id"], "label": b["label"], "window_id": b["window_id"]}
                for b in state["blocks"]
                if b["session_id"] == session
            ]
        }
    if cmd == ["block"] and args[:1] == ["inspect"]:
        b = block(state, args[1])
        return {"session_id": b["session_id"], "block": {k: b[k] for k in ("block_id", "window_id", "label")}}
    if cmd == ["block"] and args[:1] == ["close"]:
        b = block(state, args[1])
        close(b)
        state["blocks"].remove(b)
        return None
    if cmd == ["block"] and args[:1] == ["call"]:
        target, args = option(args[1:], "-b")
        b = block(state, target)
        if args[:1] == ["program_status"]:
            return {"records": records(b)}
        if args[:1] == ["process"]:
            return process(b)
    if cmd == ["capture"]:
        target, _ = option(args, "-b")
        b = block(state, target)
        with open(os.path.join(b["dir"], "screen"), "rb") as f:
            drawn = f.read().decode("utf-8", "replace")
        screen = ESCAPES.sub("", drawn)
        if any(l.startswith(("❯", "›")) for l in screen.splitlines()):
            # Its prompt was seen: what an agent's resume question waits for.
            open(os.path.join(b["dir"], "looked"), "w").close()
        raise Exit(0, out=drawn if "--format=vt" in argv else screen)
    if cmd in (["send"], ["send-key"]):
        target, args = option(args, "-b")
        b = block(state, target)
        text = args[0] if cmd == ["send"] else {"enter": "\n"}.get(args[0], "")
        with open(os.path.join(b["dir"], "input"), "a") as f:
            f.write(text)
        if cmd == ["send-key"]:
            with open(os.path.join(b["dir"], "keys"), "a") as f:
                f.write(args[0] + "\n")
            if args[0] == "enter":
                start_turn(b)
        return None
    if cmd == ["fake-restore"]:
        b = block(state, args[0])
        close(b)
        b.update(pid=0, shell=True)
        return None
    if cmd == ["focus"]:
        block(state, args[0])
        return None
    raise Exit(2, err=f"fake rex: unsupported call: {' '.join(argv)}")


def serve():
    """`fake-serve`: runs the pane's requests as this process's children,
    until the test process is gone."""
    runs = os.path.join(os.environ["FAKE_REX_PANE"], "run")
    os.makedirs(runs, exist_ok=True)
    while harness_runs() and os.path.isdir(HERE):
        for name in sorted(os.listdir(runs)):
            if not name.endswith(".json") or name.endswith(".out.json"):
                continue
            path = os.path.join(runs, name)
            out = path[: -len(".json")] + ".out.json"
            if os.path.exists(out):
                continue
            with open(path) as f:
                req = json.load(f)
            env = dict(os.environ)
            env.update(req.get("env", {}))
            for k in req.get("unset", []):
                env.pop(k, None)
            ran = subprocess.run(req["argv"], cwd=req.get("cwd"), env=env,
                                 stdin=subprocess.DEVNULL, capture_output=True, text=True)
            with open(out + ".tmp", "w") as f:
                json.dump({"code": ran.returncode, "stdout": ran.stdout,
                           "stderr": ran.stderr}, f)
            os.replace(out + ".tmp", out)
        time.sleep(0.05)
    return 0


def main():
    global SERVER
    argv = sys.argv[1:]
    if argv == ["fake-serve"]:
        return serve()
    if argv[:1] == ["-S"]:
        SERVER, argv = argv[1], argv[2:]
    if argv[:1] == ["--autostart=false"]:
        argv = argv[1:]
    code, out, err = 0, "", ""
    if argv[:1] == ["do"]:
        # `rex do <script> --all`: the watcher runs until it is stopped, or
        # until the test process that started it is gone.
        log(argv, 0)
        if argv[1:2] and argv[1].endswith(".lua"):
            while harness_runs():
                time.sleep(1)
        return 0
    with open(os.path.join(HERE, "state.lock"), "w") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        state = load()
        try:
            result = run(state, argv)
            save(state)
            # `lost`: done, but its answer never comes.
            if result is not None and not listed("lost", argv):
                out = json.dumps(result) + "\n"
        except Exit as e:
            if e.code == 0:
                save(state)
            code, out, err = e.code, e.out, e.err
        except Exception:  # a bug in the fake: say so in its log
            code, err = 2, "fake rex crashed:\n" + traceback.format_exc()
    log(argv, code, err)
    sys.stdout.write(out)
    if err:
        sys.stderr.write(err + "\n")
    return code


def harness_runs():
    """Whether the test process (`E2E_HARNESS_PID`) runs: a killed one stops
    nothing it started."""
    try:
        os.kill(int(os.environ["E2E_HARNESS_PID"]), 0)
    except ProcessLookupError:
        return False
    return True


def log(argv, code, err=""):
    entry = {"argv": argv, "exit": code}
    if err:
        entry["err"] = err
    with open(CALLS, "a") as f:
        f.write(json.dumps(entry) + "\n")


if __name__ == "__main__":
    sys.exit(main())
