#!/usr/bin/env python3
"""A fake `rex` for kitchn's end-to-end tests.

It keeps sessions, windows and panes (blocks) in `state.json` next to it,
logs every call to `calls.jsonl`, and runs each pane's command as a real
detached process whose output is the pane's screen (`panes/<n>/screen`).
Text sent to a pane is appended to `panes/<n>/input`. A pane's program
status is read from the OSC 7501 records on its screen, as Rex does.

A pane whose command has a word listed in `norun` (default: `board`, a
TUI that needs a terminal) is recorded without starting its process.

Calls whose words start with a line of `refuse` (next to it) exit 1, as a
Rex that refuses them would. Calls whose words start with a line of
`unanswered` exit 0 and print nothing, doing nothing: a Rex whose answer
was lost, so kitchn cannot tell whether a pane opened. Anything it does not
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
    for s in state["sessions"]:
        if target in (s["session_id"], s["label"]):
            return s["session_id"]
    for w in state["windows"]:
        if w["window_id"] == target:
            return w["session_id"]
    for b in state["blocks"]:
        if b["block_id"] == target:
            return b["session_id"]
    raise Exit(3, err=f"session target not found: {target}")


def block(state, target):
    for b in state["blocks"]:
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
    pid = 0
    if not set(command) & norun():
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
            "session_id": session,
            "window_id": window,
            "label": label,
            "cwd": cwd,
            "pid": pid,
            "dir": pane_dir,
        }
    )
    return block_id


def norun():
    try:
        with open(os.path.join(HERE, "norun")) as f:
            return {l.strip() for l in f if l.strip()}
    except FileNotFoundError:
        return {"board"}


def records(b):
    """The pane's program status: the last OSC 7501 record of each reporter."""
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


def refused(argv):
    return listed("refuse", argv)


def run(state, argv):
    if refused(argv):
        raise Exit(1, err="fake rex: refused")
    if listed("unanswered", argv):
        raise Exit(0)
    cmd, args = argv[:1], argv[1:]
    s, args = option(args, "-s")
    if cmd == ["session"] and args[:1] in (["list"], ["ls"]):
        return {"sessions": [dict(x) for x in state["sessions"]]}
    if cmd == ["new"]:
        title, args = option(args[1:], "--window")
        session = {"session_id": fresh(state, "session"), "label": argv[1]}
        state["sessions"].append(session)
        window = {"window_id": fresh(state, "window"), "label": title or argv[1]}
        window["session_id"] = session["session_id"]
        state["windows"].append(window)
        b = launch(state, session["session_id"], window["window_id"], "", args)
        return {
            "session_id": session["session_id"],
            "initial_windows": [{"window_id": window["window_id"], "block_ids": [b]}],
        }
    if cmd == ["window"] and args[:1] == ["new"]:
        session = session_of(state, s)
        window = {"window_id": fresh(state, "window"), "label": args[1]}
        window["session_id"] = session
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
        _, args = option(args, "--split")
        ratio, args = option(args, "--ratio")
        a = block(state, anchor)
        b = launch(state, a["session_id"], a["window_id"], label or "", args)
        rows = a.get("rows", 40)
        taken = rows * int(ratio or 50) // 100
        a["rows"] = rows - taken
        block(state, b)["rows"] = taken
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
            # As Rex: the last exit once the program ended, its child while it
            # runs. An ended program that left no exit code says nothing.
            running = alive(b["pid"])
            answer = {"pid": b["pid"], "running": running, "last_exit": None}
            if running:
                answer["child"] = {"pid": b["pid"]}
            else:
                try:
                    with open(os.path.join(b["dir"], "exit")) as f:
                        answer["last_exit"] = {"exit_code": int(f.read().strip() or 0)}
                except (FileNotFoundError, ValueError):
                    pass
            return answer
        if args[:1] == ["size"]:
            rows = b.get("rows", 40)
            return {"rows": rows, "cols": 120, "desired": [{"rows": rows}]}
    if cmd == ["capture"]:
        target, _ = option(args, "-b")
        b = block(state, target)
        with open(os.path.join(b["dir"], "screen"), "rb") as f:
            raise Exit(0, out=ESCAPES.sub("", f.read().decode("utf-8", "replace")))
    if cmd in (["send"], ["send-key"]):
        target, args = option(args, "-b")
        b = block(state, target)
        text = args[0] if cmd == ["send"] else {"enter": "\n"}.get(args[0], "")
        with open(os.path.join(b["dir"], "input"), "a") as f:
            f.write(text)
        return None
    if cmd == ["focus"]:
        block(state, args[0])
        return None
    raise Exit(2, err=f"fake rex: unsupported call: {' '.join(argv)}")


def main():
    argv = sys.argv[1:]
    code, out, err = 0, "", ""
    if argv[:1] == ["do"]:
        # `rex do <script> --all`: the watcher runs until its pane closes.
        log(argv, 0)
        if argv[1:2] and argv[1].endswith(".lua"):
            while True:
                time.sleep(3600)
        return 0
    with open(os.path.join(HERE, "state.lock"), "w") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        state = load()
        try:
            result = run(state, argv)
            save(state)
            if result is not None:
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


def log(argv, code, err=""):
    entry = {"argv": argv, "exit": code}
    if err:
        entry["err"] = err
    with open(CALLS, "a") as f:
        f.write(json.dumps(entry) + "\n")


if __name__ == "__main__":
    sys.exit(main())
