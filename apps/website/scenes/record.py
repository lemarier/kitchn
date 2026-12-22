#!/usr/bin/env python3
"""Records a website scene: real terminal panes, run on a scratch Rex server.

A scene file (scenes/<name>.json) says how the scene is shown (its frame,
tabs, layout and caption) and how it is recorded: the panes, each a
command run in a Rex block of a fixed size, the keys typed into them and
when, and how long to record. This script starts its own Rex server on a
socket in a temporary folder, with a scratch KR_HOME and a demo repository
(scenes/demo-repo.sh), so nothing touches the owner's Rex or kitchn home.
It runs the panes, samples each block's screen (`rex capture --format vt`)
every `every` seconds, keeps the samples that changed, and writes the scene
with its recordings to src/data/scenes/<name>.json, where Scene.astro
plays them with a real terminal renderer.

Usage (from the repository root, after `cargo build -p kitchn`):
  python3 apps/website/scenes/record.py KITCHN NAME [NAME ...]
`just website-scene NAME` builds kitchn and runs this.
"""

from __future__ import annotations

import json
import re
import os
import shutil
import subprocess
import sys
import threading
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
OUT = HERE.parent / "src" / "data" / "scenes"
# What the scene file may say about how it is shown; copied to the output.
SHOWN = ("frame", "title", "tabs", "activeTab", "layout", "caption", "alt", "touches")
# Typed text goes in this many characters a write: each write is a rex
# call, slow enough that the chunks read as typing.
TYPE_CHUNK = 3
# A pane's output settles for this long before the last sample.
SETTLE = 1.0


class Rex:
    """The rex CLI, pointed at one server."""

    def __init__(self, server: str) -> None:
        self.server = server

    def run(self, *args: str, check: bool = True) -> str:
        done = subprocess.run(
            ["rex", "-S", self.server, "--autostart=false", *args],
            capture_output=True,
            text=True,
            timeout=30,
            check=False,
        )
        if check and done.returncode != 0:
            raise RexError(f"rex {' '.join(args)}: {done.stderr.strip()}")
        return done.stdout

    def call(self, block: str, method: str, args: dict) -> str:
        return self.run("block", "call", "-b", block, method, json.dumps(args))


class RexError(Exception):
    """A rex command failed."""


class Driver(threading.Thread):
    """Runs one pane's steps; keeps the error that stopped it, so the
    recording fails instead of writing a scene with steps missing."""

    def __init__(self, target, *args) -> None:
        super().__init__(daemon=True)
        self.work = (target, args)
        self.error: BaseException | None = None

    def run(self) -> None:
        target, args = self.work
        try:
            target(*args)
        except BaseException as e:  # noqa: BLE001: handed to the main thread
            self.error = e


def start_server(root: Path) -> tuple[subprocess.Popen, str]:
    sock = root / "rex.sock"
    server = f"unix://{sock}"
    log = open(root / "rex.log", "w")  # noqa: SIM115: closed with the process
    proc = subprocess.Popen(
        [
            "rex", "server", "run",
            "--listen", server,
            "--state-dir", str(root / "rex-state"),
            "--restore=false",
            "--config", os.devnull,
        ],
        stdout=log,
        stderr=subprocess.STDOUT,
        # Blocks kitchn opens inherit the server's environment.
        env={**os.environ, "KR_STATUSLINE": "1"},
        stdin=subprocess.DEVNULL,
    )
    deadline = time.monotonic() + 15
    while not sock.exists():
        if proc.poll() is not None or time.monotonic() > deadline:
            sys.exit(f"the scratch Rex server did not start; see {root / 'rex.log'}")
        time.sleep(0.1)
    return proc, server


def block_of(rex: Rex, session: str, label: str) -> str:
    blocks = json.loads(rex.run("block", "ls", "-s", session, "--json"))["blocks"]
    for b in blocks:
        if b.get("label") == label:
            return b["block_id"]
    sys.exit(f"no block labelled {label} in session {session}")


def env_for(kitchn: str, root: Path, server: str) -> dict[str, str]:
    path = f"{Path(kitchn).parent}:{os.environ.get('PATH', '/usr/bin:/bin')}"
    return {
        "PATH": path,
        "KR_HOME": str(root / "kr-home"),
        "REX_SERVER": server,
        "TERM": "xterm-256color",
        "COLORTERM": "truecolor",
        "LANG": "en_US.UTF-8",
        "LC_ALL": "en_US.UTF-8",
        # A plain prompt: the scene's, not the machine's.
        "PS1": "\\[\\e[36m\\]❯\\[\\e[0m\\] ",
        "BASH_SILENCE_DEPRECATION_WARNING": "1",
        "GIT_CONFIG_GLOBAL": str(root / "gitconfig"),
        "GIT_CONFIG_NOSYSTEM": "1",
        # kitchn's Claude status line passes the user's own through, which
        # may show a cost; set, it prints nothing.
        "KR_STATUSLINE": "1",
        # Setup scripts of this folder, such as review.sh.
        "SCENES": str(HERE),
    }


def last_rows(capture: str, rows: int) -> str:
    """A `rex capture --format vt` of a block as the screen a terminal of
    `rows` rows shows: its last `rows` lines, scrollback cut, joined with
    CR LF so each starts at the left edge when played."""
    text = capture.removesuffix("\n")
    lines = text.split("\r\n") if "\r\n" in text else text.split("\n")
    return "\r\n".join(lines[-rows:])


def keep(frames: list[list], at: float, screen: str) -> None:
    """Adds `screen` at `at` seconds unless it repeats the last frame. A
    blank screen before anything was drawn (a program still starting) is
    not kept, so a scene never opens on an empty pane."""
    if not frames and not ESCAPES.sub("", screen).strip():
        return
    if not frames or frames[-1][1] != screen:
        frames.append([round(at, 2), screen])


def problems(spec: dict) -> list[str]:
    """What is wrong with a scene file, before anything starts."""
    found = []
    if spec.get("frame") not in ("window", "phone"):
        found.append("frame must be window or phone")
    plan = spec.get("record", {})
    panes = plan.get("panes", {})
    if not panes:
        found.append("record.panes names no pane")
    laid = [p.get("pane") for p in spec.get("layout", {}).get("row", [])]
    found += [f"layout names {p}, which is not recorded" for p in laid if p not in panes]
    found += [f"pane {p} is recorded but not laid out" for p in panes if p not in laid]
    seconds = plan.get("seconds", 0)
    for t in spec.get("touches", []):
        size = panes.get(t.get("pane"), {})
        if not (
            spec.get("frame") == "phone"
            and 0 < t.get("at", 0) < (seconds or float("inf"))
            and 0 <= t.get("row", -1) < size.get("rows", 0)
            and 0 <= t.get("col", -1) < size.get("cols", 0)
        ):
            found.append("each touch is on a phone, inside its pane and the recording")
    pace = plan.get("pace")
    if pace is not None and not (pace.get("speed", 0) > 0 and pace.get("maxGap", 0) > 0):
        found.append("pace needs a speed and a maxGap above 0")
    for p in plan.get("prompts", []):
        if not (p.get("text") and p.get("keys")):
            found.append("each prompt needs its text and the keys that answer it")
        elif "trust" in p["text"].lower():
            found.append(
                "a trust prompt is never answered: answering saves trust in the agent "
                f"config of whoever records; trust {ROOT}'s demo repository once instead"
            )
    for name, how in panes.items():
        if not (0 < how.get("cols", 0) <= 300 and 0 < how.get("rows", 0) <= 120):
            found.append(f"pane {name}: cols and rows must be set and sensible")
        attach = how.get("attach")
        if bool(how.get("command")) == bool(attach):
            found.append(f"pane {name}: give a command or an attach, not both or neither")
        if attach is not None and not (isinstance(attach, dict) and ({"block", "window"} & attach.keys())):
            found.append(f"pane {name}: attach names a block or a window label")
        for step in how.get("steps", []):
            if "when" in step:
                if not step["when"]:
                    found.append(f"pane {name}: a step waits for empty text")
            elif not 0 <= step.get("at", -1) < seconds:
                found.append(f"pane {name}: a step at {step.get('at')} is outside the recording")
            if not ("type" in step or "keys" in step):
                found.append(f"pane {name}: a step at {step.get('at')} types nothing")
    return found


# Text no scene may show: a cost, a token count, or an email address
# outside example.com.
COST = re.compile(r"\$\s?\d+(?:\.\d+)?")
TOKENS = re.compile(r"\b\d[\d.,]*\s?[kKmM]?\s+tokens\b")
EMAIL = re.compile(r"[\w.+-]+@(?!example\.com\b)[\w-]+(?:\.[\w-]+)+")
# A machine's own folders: temporary ones, and anyone's home.
MACHINE_PATH = re.compile(r"/private\b|/var/folders\b|/tmp/|/Users/|/home/")
ESCAPES = re.compile(r"\x1b\[[0-9;?]*[A-Za-z]")


def private_words() -> list[str]:
    """What identifies the person recording: their home folder, login name
    and git email."""
    words = [str(Path.home()), Path.home().name]
    email = subprocess.run(
        ["git", "config", "--global", "user.email"], capture_output=True, text=True, check=False
    ).stdout.strip()
    return [w for w in [*words, email] if len(w) > 2]


# Every scene records here, one at a time. Fixed, so the agents' folder
# trust is given once per machine for its demo repository and never again:
# Codex reads trust only from its own config, not from its command line.
# Short, so a path rarely wraps before home_paths can shorten it to ~.
ROOT = Path("/tmp/ks-cook")


def home_paths(screen: str, root: Path) -> str:
    """`screen` with the scene's root folder shown as `~`, as if the scene
    ran in a home of its own: `/tmp/ks-cook/acme-storefront` reads
    `~/acme-storefront`. Both spellings of the root are rewritten, the
    resolved one first (macOS shows /tmp as /private/tmp)."""
    for prefix in sorted({str(root.resolve()), str(root)}, key=len, reverse=True):
        screen = screen.replace(prefix, "~")
    return screen


def leaks(screen: str, private: list[str]) -> list[str]:
    """Why `screen` must not be published: the private words, machine
    folders, costs, token counts and email addresses it shows. Each is also
    looked for across rows, where a long path wraps."""
    rows = ESCAPES.sub("", screen)
    text = rows + "\n" + rows.replace("\r\n", "").replace("\n", "")
    found = [f"shows {w!r}" for w in private if w in text]
    found += [f"shows a cost: {m.group(0)!r}" for m in COST.finditer(text)]
    found += [f"shows a token count: {m.group(0)!r}" for m in TOKENS.finditer(text)]
    found += [f"shows an email address: {m.group(0)!r}" for m in EMAIL.finditer(text)]
    found += [f"shows a machine folder: {m.group(0)!r}" for m in MACHINE_PATH.finditer(text)]
    # A leak seen in a row and again in the joined rows is one leak.
    return list(dict.fromkeys(found))


def screen(rex: Rex, block: str, rows: int) -> str:
    return last_rows(rex.run("capture", "-b", block, "--format", "vt"), rows)


def retime(frames: list[list], speed: float, max_gap: float) -> list[list]:
    """`frames` played `speed` times faster, with no wait between two frames
    longer than `max_gap` seconds: a recording of minutes of agent work
    plays in a short loop. Times are rounded to hundredths."""
    out: list[list] = []
    clock = 0.0
    for i, (at, screen) in enumerate(frames):
        if i:
            clock += min((at - frames[i - 1][0]) / speed, max_gap)
        out.append([round(clock, 2), screen])
    return out


def thin(frames: list[list], min_gap: float) -> list[list]:
    """`frames` without those shown less than `min_gap` seconds after the
    last one kept; the final frame always stays."""
    out: list[list] = []
    for i, frame in enumerate(frames):
        last = i == len(frames) - 1
        if not out or frame[0] - out[-1][0] >= min_gap:
            out.append(frame)
        elif last and len(out) > 1:
            out[-1] = frame
        elif last:
            out.append(frame)
    return out


def sessions(rex: Rex) -> list[str]:
    return [s["label"] for s in json.loads(rex.run("ls", "--json"))["sessions"]]


def find_block(rex: Rex, attach: dict) -> str | None:
    """The block an `attach` names, in any session: the first whose label
    starts with `block` and whose window's label starts with `window`
    (either may be left out)."""
    for session in sessions(rex):
        blocks = json.loads(rex.run("block", "ls", "-s", session, "--json"))["blocks"]
        windows = json.loads(rex.run("window", "ls", "-s", session, "--json"))["windows"]
        in_window = {
            w["window_id"] for w in windows if str(w.get("label", "")).startswith(attach.get("window", ""))
        }
        for b in blocks:
            if b.get("window_id") in in_window and str(b.get("label", "")).startswith(attach.get("block", "")):
                return b["block_id"]
    return None


def text_of(rex: Rex, block: str) -> str:
    return rex.run("capture", "-b", block, check=False)


class Prompts(threading.Thread):
    """Answers the prompts a scene names (an agent asking to trust the demo
    repository) in any block of the scratch server, once per block."""

    def __init__(self, rex: Rex, prompts: list[dict]) -> None:
        super().__init__(daemon=True)
        self.rex, self.prompts = rex, prompts
        self.answered: set[tuple[str, str]] = set()
        self.stop = threading.Event()

    def run(self) -> None:
        while not self.stop.wait(1.0):
            try:
                for session in sessions(self.rex):
                    listed = json.loads(self.rex.run("block", "ls", "-s", session, "--json"))
                    for b in listed["blocks"]:
                        shown = text_of(self.rex, b["block_id"])
                        for p in self.prompts:
                            key = (b["block_id"], p["text"])
                            if key not in self.answered and p["text"] in shown:
                                self.rex.call(b["block_id"], "write", {"data": p["keys"]})
                                self.answered.add(key)
            except (RexError, json.JSONDecodeError, KeyError):
                continue  # a block closed between the listing and the capture


def stop_processes(root: Path) -> None:
    """Stops every process started from the scene's scratch root: kitchn
    runs from root/bin, so its watcher, sous-chef launchers and headless
    agents all carry the root in their command line."""
    for sig in ("-TERM", "-KILL"):
        subprocess.run(["pkill", sig, "-f", f"{root}/"], check=False, capture_output=True)
        time.sleep(1)


def record(kitchn: str, name: str) -> Path:
    spec = json.loads((HERE / f"{name}.json").read_text(encoding="utf-8"))
    if found := problems(spec):
        sys.exit(f"{name}.json: " + "; ".join(found))
    plan = spec["record"]
    root = ROOT
    if root.exists():
        sys.exit(f"{root} exists: another recording runs, or one was stopped; remove it once none runs")
    root.mkdir(parents=True)
    # kitchn runs from the root: briefs and hooks name this copy, not the
    # build in someone's checkout.
    (root / "bin").mkdir()
    shutil.copy2(kitchn, root / "bin" / "kitchn")
    kitchn = str(root / "bin" / "kitchn")
    repo = root / "acme-storefront"
    proc, server = start_server(root)
    rex = Rex(server)
    prompts = Prompts(rex, plan.get("prompts", []))
    try:
        env = env_for(kitchn, root, server)
        (root / "gitconfig").write_text(
            "[user]\n\tname = Dana\n\temail = dana@example.com\n"
            "[commit]\n\tgpgsign = false\n[init]\n\tdefaultBranch = main\n",
            encoding="utf-8",
        )
        if "config" in plan:
            (root / "kr-home").mkdir()
            (root / "kr-home" / "config.json").write_text(json.dumps(plan["config"]), encoding="utf-8")
        subprocess.run(
            ["sh", str(HERE / "demo-repo.sh"), str(repo)], env=env, check=True, capture_output=True
        )
        if plan.get("prompts"):
            prompts.start()
        for command in plan.get("setup", []):
            subprocess.run(
                ["sh", "-c", command.replace("kitchn ", f"{kitchn} ")],
                cwd=repo,
                env=env,
                check=True,
                timeout=float(plan.get("setupSeconds", 120)),
            )

        session = f"scene-{name}"
        panes = plan["panes"]
        blocks: dict[str, str] = {}
        env_args = [a for k, v in env.items() for a in ("--env", f"{k}={v}")]
        started = False
        for pane, how in panes.items():
            if "attach" in how:
                deadline = time.monotonic() + 60
                while (block := find_block(rex, how["attach"])) is None:
                    if time.monotonic() > deadline:
                        sys.exit(f"{name}: no block for pane {pane} ({how['attach']}) within 60s")
                    time.sleep(1)
                blocks[pane] = block
            else:
                command = [kitchn if c == "kitchn" else c for c in how["command"]]
                common = ["--cwd", str(repo), "--shell=none", *env_args]
                if not started:
                    rex.run("new", session, *common, "--", *command)
                    first = json.loads(rex.run("block", "ls", "-s", session, "--json"))["blocks"][0]
                    rex.run("block", "rename", first["block_id"], pane)
                    started = True
                else:
                    rex.run("run", "-s", session, "--label", pane, "--focus=false", *common, "--", *command)
                blocks[pane] = block_of(rex, session, pane)
            rex.call(blocks[pane], "resize", {"columns": how["cols"], "rows": how["rows"]})

        seconds = float(plan["seconds"])
        every = float(plan.get("every", 0.25))
        frames: dict[str, list[list]] = {p: [] for p in panes}
        start = time.monotonic()

        def drive(pane: str, steps: list[dict]) -> None:
            """Types one pane's steps in order: each at its time, or once
            the pane shows its `when` text."""
            for step in steps:
                if "when" in step:
                    while step["when"] not in text_of(rex, blocks[pane]):
                        if time.monotonic() - start > seconds:
                            last = home_paths(text_of(rex, blocks[pane]), root).rstrip()
                            raise RexError(f"pane {pane} never showed {step['when']!r}; it shows:\n{last}")
                        time.sleep(0.5)
                else:
                    wait = step["at"] - (time.monotonic() - start)
                    if wait > 0:
                        time.sleep(wait)
                text = step.get("type", "")
                for i in range(0, len(text), TYPE_CHUNK):
                    rex.call(blocks[pane], "write", {"data": text[i : i + TYPE_CHUNK]})
                if "keys" in step:
                    rex.call(blocks[pane], "write", {"data": step["keys"]})

        drivers = [Driver(drive, pane, how.get("steps", [])) for pane, how in panes.items()]
        for d in drivers:
            d.start()

        def sample(at: float) -> None:
            for pane, block in blocks.items():
                keep(frames[pane], at, home_paths(screen(rex, block, panes[pane]["rows"]), root))

        while (now := time.monotonic() - start) <= seconds:
            sample(now)
            time.sleep(max(0.0, every - (time.monotonic() - start - now)))
        for d in drivers:
            d.join(timeout=5)
            if d.is_alive():
                sys.exit(f"{name}: a pane's steps ran past the {seconds}s recording")
            if d.error is not None:
                sys.exit(f"{name}: a pane's steps failed: {d.error}: nothing written")
        time.sleep(SETTLE)
        sample(seconds)

        private = private_words()
        for pane, kept in frames.items():
            for at, text in kept:
                if found := leaks(text, private):
                    sys.exit(f"{name}: pane {pane} at {at}s " + "; ".join(found) + ": nothing written")

        pace = plan.get("pace")
        if pace:
            frames = {
                p: thin(retime(kept, float(pace["speed"]), float(pace["maxGap"])), float(pace.get("minGap", 0)))
                for p, kept in frames.items()
            }
            seconds = max(kept[-1][0] for kept in frames.values() if kept)

        out = {k: spec[k] for k in SHOWN if k in spec}
        out["name"] = name
        out["seconds"] = seconds
        out["panes"] = {
            pane: {"cols": how["cols"], "rows": how["rows"], "frames": frames[pane]}
            for pane, how in panes.items()
        }
        OUT.mkdir(parents=True, exist_ok=True)
        path = OUT / f"{name}.json"
        path.write_text(json.dumps(out, ensure_ascii=False, indent=1) + "\n", encoding="utf-8")
        return path
    finally:
        prompts.stop.set()
        for label in sessions_or_none(rex):
            rex.run("kill", label, check=False)
        rex.run("server", "stop", check=False)
        try:
            proc.wait(timeout=10)
        except subprocess.TimeoutExpired:
            proc.kill()
        stop_processes(root)
        shutil.rmtree(root, ignore_errors=True)


def sessions_or_none(rex: Rex) -> list[str]:
    try:
        return sessions(rex)
    except (RexError, json.JSONDecodeError, KeyError):
        return []


def main() -> None:
    if len(sys.argv) < 3:
        sys.exit(__doc__)
    kitchn = os.path.abspath(sys.argv[1])
    if not (os.path.isfile(kitchn) and os.access(kitchn, os.X_OK)):
        sys.exit(f"no kitchn executable at {kitchn}")
    if shutil.which("rex") is None:
        sys.exit("rex is not on PATH")
    for name in sys.argv[2:]:
        if not (HERE / f"{name}.json").is_file():
            known = sorted(p.stem for p in HERE.glob("*.json"))
            sys.exit(f"no scene {name}; known: {', '.join(known)}")
        print(record(kitchn, name))


if __name__ == "__main__":
    main()
