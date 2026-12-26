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

import bisect
import contextlib
import json
import re
import os
import shlex
import shutil
import signal
import subprocess
import sys
import threading
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
OUT = HERE.parent / "src" / "data" / "scenes"
# What the scene file may say about how it is shown; copied to the output.
SHOWN = ("frame", "scheme", "title", "tabs", "activeTab", "layout", "caption", "alt", "touches")
# Typed text goes in this many characters a write: each write is a rex
# call, slow enough that the chunks read as typing.
TYPE_CHUNK = 3
# A pane's output settles for this long before the last sample.
SETTLE = 1.0
# How long the scratch Rex server may take to open its socket, in seconds.
START = 15.0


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


# Where a scene finds its programs: its own bin first, then the system's.
SYSTEM_PATH = "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin"

# A plain prompt: the scene's, not the machine's.
PROMPT = "\\[\\e[36m\\]❯\\[\\e[0m\\] "


def scene_env(root: Path) -> dict[str, str]:
    """What every program of a scene runs with, setup and agents alike:
    a home of its own at `root`, so `~` reads as `~` and nothing of the
    recorder's is read (their git identity, Codex memories, instructions,
    hooks and sessions, temporary folder, login name). Built from nothing,
    not from the recorder's environment."""
    return {
        "HOME": str(root),
        "USER": "dana",
        "LOGNAME": "dana",
        "SHELL": os.environ.get("SHELL", "/bin/zsh"),
        "PATH": f"{root / 'bin'}:{SYSTEM_PATH}",
        "TMPDIR": f"{root / 'tmp'}/",
        "CODEX_HOME": str(root / ".codex"),
        "GIT_CONFIG_GLOBAL": str(root / ".gitconfig"),
        "GIT_CONFIG_NOSYSTEM": "1",
        "TERM": "xterm-256color",
        "COLORTERM": "truecolor",
        "LANG": "en_US.UTF-8",
        "LC_ALL": "en_US.UTF-8",
        "PS1": PROMPT,
        "BASH_SILENCE_DEPRECATION_WARNING": "1",
        # No __pycache__ in the demo repository for a cook to clean up.
        "PYTHONDONTWRITEBYTECODE": "1",
        # kitchn's Claude status line passes the user's own through, which
        # may show a cost; set, it prints nothing.
        "KR_STATUSLINE": "1",
        "KR_HOME": str(root / "kr-home"),
    }


def codex_config(root: Path) -> str:
    """The scene's own Codex config: agents that work in their workspace
    and ask only when they need more, Codex's reviewer deciding what they
    ask (so no prompt waits for a person), at high effort, with no memories, and
    the demo repository trusted under both spellings of the root (macOS
    shows /tmp as /private/tmp). Written, never taken from the recorder's."""
    repos = sorted({str(root / "acme-storefront"), str(root.resolve() / "acme-storefront")})
    trusted = "".join(f'\n[projects."{r}"]\ntrust_level = "trusted"\n' for r in repos)
    settings = (
        'approval_policy = "on-request"\napprovals_reviewer = "guardian_subagent"\n'
        'sandbox_mode = "workspace-write"\nmodel_reasoning_effort = "high"\n'
    )
    memories = "[memories]\ngenerate_memories = false\nuse_memories = false\n"
    return f"{settings}\n[features]\nmemories = false\n\n{memories}{trusted}"


def make_home(root: Path, programs: dict[str, str], codex_login: Path | None = None) -> None:
    """Writes the scene's home at `root`: Dana's unsigned git identity, the
    Codex config, a temporary folder, and `programs` (name to path) linked
    into its bin. With `codex_login`, the scene's `.codex/auth.json` is a
    link to it, the one thing taken from the recorder's Codex: one file, so
    a token refresh reaches the real one, where a copy would fork it."""
    (root / "tmp").mkdir(exist_ok=True)
    (root / "bin").mkdir(exist_ok=True)
    (root / ".codex").mkdir(exist_ok=True)
    (root / ".gitconfig").write_text(
        "[user]\n\tname = Dana\n\temail = dana@example.com\n"
        "[commit]\n\tgpgsign = false\n[tag]\n\tgpgsign = false\n[init]\n\tdefaultBranch = main\n",
        encoding="utf-8",
    )
    (root / ".codex" / "config.toml").write_text(codex_config(root), encoding="utf-8")
    for name, path in programs.items():
        (root / "bin" / name).symlink_to(Path(path).resolve())
    if codex_login is not None and codex_login.is_file():
        (root / ".codex" / "auth.json").symlink_to(codex_login)


def recorders_codex_login() -> Path:
    """The recorder's Codex login file: in `$CODEX_HOME`, else `~/.codex`."""
    home = os.environ.get("CODEX_HOME") or str(Path.home() / ".codex")
    return Path(home) / "auth.json"


def login_unlinked(root: Path) -> bool:
    """Whether Codex put a file of its own where the scene's login link
    was: it may hold the only current refresh token, so it is not removed
    with the root."""
    auth = root / ".codex" / "auth.json"
    return auth.exists() and not auth.is_symlink()


def unlinked_message(root: Path, own: Path) -> str:
    """What to do with the login file Codex left in `root`, when the
    recorder's `own` may have been renewed since by another sign-in."""
    left = root / ".codex" / "auth.json"
    listed = shlex.join(["ls", "-lLt", str(left), str(own)])
    return (
        f"Codex replaced the login link {left} with a file: nothing written, and {root} is kept. "
        f"Either that file or your own {own} may be your current login. "
        f"See which is newer, listed first by: {listed}\n"
        f"If yours is missing, put {left} in its place. "
        f"If {left} is newer, keep a copy of yours first, then put {left} in its place. "
        f"If yours is newer, you signed in again since: leave it as it is. Then remove {root}."
    )


def needs_codex_login(plan: dict, root: Path) -> bool:
    """Whether the scene starts Codex with no login in its own home."""
    stations = plan.get("config", {}).get("stations", {}).values()
    uses = any(s.get("agent") == "codex" for s in stations)
    return uses and not (root / ".codex" / "auth.json").exists()


@contextlib.contextmanager
def stops_held():
    """Holds TERM and Ctrl-C while its block runs, and lets the first one
    that came act after it: a stop must not land between starting a process
    and knowing it, nor cut short the cleanup."""
    came: list[int] = []
    before = {s: signal.signal(s, lambda n, _: came.append(n)) for s in (signal.SIGTERM, signal.SIGINT)}
    try:
        yield
    finally:
        for s, handler in before.items():
            signal.signal(s, handler)
    if came:
        signal.raise_signal(came[0])


def start_server(root: Path, server: str) -> subprocess.Popen:
    rex_program = shutil.which("rex")
    if rex_program is None:
        sys.exit("no rex on PATH")
    sock = Path(server.removeprefix("unix://"))
    log = open(root / "rex.log", "w")  # noqa: SIM115: closed with the process
    with stops_held():
        proc = subprocess.Popen(
            [
                rex_program, "server", "run",
                "--listen", server,
                "--state-dir", str(root / "rex-state"),
                "--restore=false",
                "--config", os.devnull,
            ],
            stdout=log,
            stderr=subprocess.STDOUT,
            # Blocks kitchn opens inherit the server's environment.
            env={**scene_env(root), "REX_SERVER": server},
            stdin=subprocess.DEVNULL,
        )
    deadline = time.monotonic() + START
    while not sock.exists():
        if proc.poll() is not None or time.monotonic() > deadline:
            proc.kill()
            said = (root / "rex.log").read_text(encoding="utf-8", errors="replace")[-2000:]
            sys.exit(f"the scratch Rex server did not start:\n{printable(said, private_words())}")
        time.sleep(0.1)
    return proc


def block_of(rex: Rex, session: str, label: str) -> str:
    blocks = json.loads(rex.run("block", "ls", "-s", session, "--json"))["blocks"]
    for b in blocks:
        if b.get("label") == label:
            return b["block_id"]
    sys.exit(f"no block labelled {label} in session {session}")


def env_for(root: Path, server: str) -> dict[str, str]:
    """The environment of the scene's setup commands: the scene's own, on
    its scratch Rex server."""
    return {
        **scene_env(root),
        "REX_SERVER": server,
        # Setup scripts of this folder, such as review.sh.
        "SCENES": str(HERE),
    }


def views_of(spec: dict) -> list[list[dict]]:
    """The scene's views, each a row of panes: one per tab when the layout
    is by tabs (`layout.tabs`), else the one row (`layout.row`)."""
    layout = spec.get("layout", {})
    if "tabs" in layout:
        return [view.get("row", []) for view in layout["tabs"]]
    return [layout.get("row", [])]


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
    if spec.get("scheme", "dark") != "dark":
        found.append("scheme is dark, or left out to follow the reader's")
    plan = spec.get("record", {})
    panes = plan.get("panes", {})
    if not panes:
        found.append("record.panes names no pane")
    views = views_of(spec)
    laid = [p.get("pane") for row in views for p in row]
    found += [f"layout names {p}, which is not recorded" for p in laid if p not in panes]
    found += [f"pane {p} is recorded but not laid out" for p in panes if p not in laid]
    found += [f"pane {p} is laid out more than once" for p in dict.fromkeys(laid) if laid.count(p) > 1]
    tabbed = "tabs" in spec.get("layout", {})
    if tabbed:
        if len(views) != len(spec.get("tabs", [])):
            found.append("layout.tabs needs one row for each of the scene's tabs")
        sizes = {
            (sum(panes.get(p.get("pane"), {}).get("cols", 0) for p in row),
             max((panes.get(p.get("pane"), {}).get("rows", 0) for p in row), default=0))
            for row in views
        }
        if len(sizes) > 1:
            found.append("each tab's panes add up to the same columns and rows, so the window keeps its size")
    seconds = plan.get("seconds", 0)
    for s in plan.get("switches", []):
        if not tabbed:
            found.append("switches need a layout by tabs")
            break
        if not 0 <= s.get("tab", -1) < len(views):
            found.append(f"a switch to tab {s.get('tab')}, which the layout has not")
        if "when" in s and (not s["when"] or s.get("pane") not in panes):
            found.append("a switch that waits for text names the text and a recorded pane")
        if not ("when" in s or s.get("after", 0) > 0):
            found.append("a switch waits for text, a number of seconds, or both")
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
            if "after" in step and not ("when" in step and step["after"] >= 0):
                found.append(f"pane {name}: a step waits `after` seconds only once its `when` text shows")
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
    resolved one first (macOS shows /tmp as /private/tmp). A row keeps its
    width: spaces in the style of its end make up for the shorter path, or
    a coloured band would stop short of the pane's edge."""
    prefixes = sorted({str(root.resolve()), str(root)}, key=len, reverse=True)
    return "\n".join(home_row(row, prefixes) for row in screen.split("\n"))


def home_row(row: str, prefixes: list[str]) -> str:
    """One row of `home_paths`."""
    was = len(row)
    for prefix in prefixes:
        row = row.replace(prefix, "~")
        # A path the screen cuts with an ellipsis inside the root:
        # `/tmp/ks…` reads `~…`.
        for end in range(len(prefix) - 1, prefix.index("/", 1), -1):
            row = row.replace(prefix[:end] + "…", "~…")
    return widen(row, was - len(row))


ROW_END = re.compile(r"(?:\x1b\[0?m)*\r?$")


def widen(row: str, by: int) -> str:
    """`row` with `by` more spaces at its end, before what resets its style."""
    end = ROW_END.search(row)
    at = end.start() if end else len(row)
    return row[:at] + " " * by + row[at:]


def leaks(screen: str, private: list[str]) -> list[str]:
    """Why `screen` must not be published: the private words, machine
    folders, costs, token counts and email addresses it shows. Each is also
    looked for across rows, where a long path wraps."""
    rows = ESCAPES.sub("", screen)
    text = rows + "\n" + rows.replace("\r\n", "").replace("\n", "")
    # An address is never repeated, not even in the refusal.
    found = [f"shows {'your git email' if '@' in w else repr(w)}" for w in private if w in text]
    found += [f"shows a cost: {m.group(0)!r}" for m in COST.finditer(text)]
    found += [f"shows a token count: {m.group(0)!r}" for m in TOKENS.finditer(text)]
    found += ["shows an email address" for _ in EMAIL.finditer(text)]
    found += [f"shows a machine folder: {m.group(0)!r}" for m in MACHINE_PATH.finditer(text)]
    # A leak seen in a row and again in the joined rows is one leak.
    return list(dict.fromkeys(found))


def masked(screen: str, private: list[str]) -> str:
    """`screen` as plain rows with what `leaks` finds in a row hidden, so a
    refused screen can be printed to see what showed it."""
    text = ESCAPES.sub("", screen).replace("\r\n", "\n")
    for w in private:
        text = text.replace(w, "[hidden]")
    for pattern in (COST, TOKENS, EMAIL, MACHINE_PATH):
        text = pattern.sub("[hidden]", text)
    return text


def printable(screen: str, private: list[str]) -> str:
    """`screen` as an error may print it: `masked`, or not at all when what
    must be hidden runs over from one row to the next."""
    text = masked(screen, private)
    return "[not shown: it holds something private]" if leaks(text, private) else text


def screen(rex: Rex, block: str, rows: int) -> str:
    return last_rows(rex.run("capture", "-b", block, "--format", "vt"), rows)


def pacer(times: list[float], speed: float, max_gap: float):
    """The played second of each recorded one, on one clock for every pane
    of a scene: `speed` times faster, with no wait between two of `times`
    (every pane's frames and the tab switches) longer than `max_gap`
    seconds, so minutes of agent work play in a short loop and what one
    pane shows stays in step with the others. The first of `times` plays
    at 0; times are rounded to hundredths."""
    marks = sorted(set(times))
    played: list[float] = []
    for i, at in enumerate(marks):
        played.append(played[-1] + min((at - marks[i - 1]) / speed, max_gap) if i else 0.0)

    def at(second: float) -> float:
        i = bisect.bisect_right(marks, second) - 1
        if i < 0:
            return 0.0
        return round(played[i] + min((second - marks[i]) / speed, max_gap), 2)

    return at


def screen_unless_closed(rex: Rex, block: str, how: dict) -> str | None:
    """The pane's screen, or None once the block kitchn opened for it is
    gone: kitchn closes a finished cook's tab, and the pane then keeps the
    last screen it showed. A block that is still there is read once more,
    and a second failure stops the recording, as a scene must not go on
    with an old screen. A block the recorder opened is never closed under
    it, so its failure stops the recording at once."""
    try:
        return screen(rex, block, how["rows"])
    except RexError:
        if "attach" not in how:
            raise
        if not is_open(rex, block):
            return None
        return screen(rex, block, how["rows"])


def is_open(rex: Rex, block: str) -> bool:
    """Whether any session still has `block`."""
    return any(
        b["block_id"] == block
        for session in sessions(rex)
        for b in json.loads(rex.run("block", "ls", "-s", session, "--json"))["blocks"]
    )


def retime(frames: list[list], played) -> list[list]:
    """`frames` at the seconds `played` (a `pacer`) gives them."""
    return [[played(at), screen] for at, screen in frames]


def shown_spans(switches: list[list], tab: int, end: float) -> list[tuple[float, float]]:
    """When `tab` is in front, as (from, to) played seconds, given the
    scene's `switches` ([second, tab], the first at 0) and its `end`."""
    spans = []
    for i, (at, to) in enumerate(switches):
        until = switches[i + 1][0] if i + 1 < len(switches) else end
        if to == tab and until > at:
            spans.append((at, until))
    return spans


def trim_hidden(frames: list[list], spans: list[tuple[float, float]]) -> list[list]:
    """`frames` without those nobody sees: a pane's frames while its tab is
    behind another are dropped, but for the last one before its tab comes
    to the front (the screen it opens on) and the final frame (its
    poster). The first one kept plays from 0, so the panes, whose frames
    are the scene's clock, still start together."""
    def seen(at: float) -> bool:
        return any(start <= at < stop for start, stop in spans)

    opens = opening(frames, [start for start, _ in spans])
    last = len(frames) - 1
    return from_zero([f for i, f in enumerate(frames) if seen(f[0]) or i in opens or i == last])


def from_zero(frames: list[list]) -> list[list]:
    """`frames` with the first shown from the scene's start: a pane drawn a
    moment after the others opens on that screen, and every pane of the
    scene loops on the same length."""
    return [[0.0, frames[0][1]], *frames[1:]] if frames else []


def opening(frames: list[list], starts: list[float]) -> set[int]:
    """Which of `frames` a tab opens on when it comes to the front at each
    of `starts`: the last one at or before it."""
    before = ([i for i, (at, _) in enumerate(frames) if at <= start] for start in starts)
    return {shown[-1] for shown in before if shown}


def thin(frames: list[list], min_gap: float, starts: list[float]) -> list[list]:
    """`frames` without those shown less than `min_gap` seconds after the
    last one kept. The final frame always stays, and so does the one the
    pane's tab opens on at each of `starts`."""
    out: list[list] = []
    opens = opening(frames, starts)
    replaceable = False
    for i, frame in enumerate(frames):
        last = i == len(frames) - 1
        if not out or i in opens or frame[0] - out[-1][0] >= min_gap:
            out.append(frame)
            replaceable = len(out) > 1 and i not in opens
        elif last and replaceable:
            out[-1] = frame
        elif last:
            out.append(frame)
    return out


def paced(
    frames: dict[str, list[list]], switched: list[list], pace: dict, tab_of: dict[str, int]
) -> tuple[dict[str, list[list]], list[list], float]:
    """The recorded `frames` of each pane and the tab switches at the
    seconds they play, by the scene's `pace`, and the scene's length.
    `tab_of` is the tab each pane is in."""
    played = pacer(
        [at for kept in frames.values() for at, _ in kept] + [at for at, _ in switched],
        float(pace["speed"]),
        float(pace["maxGap"]),
    )
    switched = [[played(at), tab] for at, tab in switched]
    min_gap = float(pace.get("minGap", 0))
    frames = {
        p: thin(retime(kept, played), min_gap, [at for at, tab in switched if tab == tab_of[p]])
        for p, kept in frames.items()
    }
    last = max(kept[-1][0] for kept in frames.values() if kept)
    return frames, switched, scene_end(last, switched, float(pace["maxGap"]))


def scene_end(last: float, switched: list[list], hold: float) -> float:
    """The scene's length: `last`, or `hold` seconds past the last tab
    switch when that comes at `last` or later, so its tab is seen before
    the scene loops."""
    at = max((at for at, _ in switched), default=0.0)
    return round(at + hold, 2) if switched and at >= last else last


def sessions(rex: Rex) -> list[str]:
    return [s["label"] for s in json.loads(rex.run("ls", "--json"))["sessions"]]


def find_block(rex: Rex, attach: dict, taken: frozenset[str] = frozenset()) -> str | None:
    """The block an `attach` names, in any session: the first whose label
    starts with `block` and whose window's label starts with `window`
    (either may be left out), and that no other pane records (`taken`):
    a window's other block, such as the agent beside its board."""
    for session in sessions(rex):
        blocks = json.loads(rex.run("block", "ls", "-s", session, "--json"))["blocks"]
        windows = json.loads(rex.run("window", "ls", "-s", session, "--json"))["windows"]
        in_window = {
            w["window_id"] for w in windows if str(w.get("label", "")).startswith(attach.get("window", ""))
        }
        for b in blocks:
            if (
                b.get("window_id") in in_window
                and str(b.get("label", "")).startswith(attach.get("block", ""))
                and b["block_id"] not in taken
            ):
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


def prepare(root: Path, kitchn: str, plan: dict, name: str, server: str) -> subprocess.Popen:
    """Fills the scene's new root and starts its Rex server. The caller
    cleans up, also when this fails half way."""
    # kitchn runs from the root: briefs and hooks name this copy, not the
    # build in someone's checkout. The agents run from its bin too, as
    # links: ~/bin/codex, never a path in the recorder's home. So does rex,
    # which kitchn runs and the scene's PATH does not otherwise reach.
    programs = {a: p for a in ("rex", "codex", "claude") if (p := shutil.which(a))}
    make_home(root, programs, recorders_codex_login())
    shutil.copy2(kitchn, root / "bin" / "kitchn")
    if needs_codex_login(plan, root):
        sys.exit(f"{name}: the scene's Codex has no login in {root}/.codex: nothing recorded")
    return start_server(root, server)


def clean_up(root: Path, rex: Rex, proc: subprocess.Popen | None, name: str) -> None:
    """Stops all the scene started and removes its root. `proc` is None when
    the recording ended before its server was known to run; a server that
    was still starting is then found by the root in its command line."""
    try:
        for label in sessions_or_none(rex):
            rex.run("kill", label, check=False)
        rex.run("server", "stop", check=False)
        if proc is not None:
            proc.wait(timeout=10)
    except subprocess.TimeoutExpired:
        if proc is not None:
            proc.kill()
    stop_processes(root)
    if login_unlinked(root):
        sys.exit(f"{name}: {unlinked_message(root, recorders_codex_login())}")
    shutil.rmtree(root, ignore_errors=True)


def record(kitchn: str, name: str) -> Path:
    spec = json.loads((HERE / f"{name}.json").read_text(encoding="utf-8"))
    if found := problems(spec):
        sys.exit(f"{name}.json: " + "; ".join(found))
    plan = spec["record"]
    root = ROOT
    if root.exists():
        sys.exit(f"{root} exists: another recording runs, or one was stopped; remove it once none runs")
    server = f"unix://{root / 'rex.sock'}"
    rex = Rex(server)
    prompts = Prompts(rex, plan.get("prompts", []))
    proc = None
    root.mkdir(parents=True)
    try:
        proc = prepare(root, kitchn, plan, name, server)
        kitchn = str(root / "bin" / "kitchn")
        repo = root / "acme-storefront"
        env = env_for(root, server)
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
                while (block := find_block(rex, how["attach"], frozenset(blocks.values()))) is None:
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
                            last = printable(home_paths(text_of(rex, blocks[pane]), root).rstrip(), private_words())
                            raise RexError(f"pane {pane} never showed {step['when']!r}; it shows:\n{last}")
                        time.sleep(0.5)
                    time.sleep(float(step.get("after", 0)))
                else:
                    wait = step["at"] - (time.monotonic() - start)
                    if wait > 0:
                        time.sleep(wait)
                text = step.get("type", "")
                for i in range(0, len(text), TYPE_CHUNK):
                    rex.call(blocks[pane], "write", {"data": text[i : i + TYPE_CHUNK]})
                if "keys" in step:
                    rex.call(blocks[pane], "write", {"data": step["keys"]})

        switched: list[list] = []

        def switch(switches: list[dict]) -> None:
            """Notes when each of the scene's tab switches comes: once its
            pane shows its `when` text, then `after` seconds more."""
            for s in switches:
                if "when" in s:
                    while s["when"] not in text_of(rex, blocks[s["pane"]]):
                        if time.monotonic() - start > seconds:
                            raise RexError(f"pane {s['pane']} never showed {s['when']!r} to switch to tab {s['tab']}")
                        time.sleep(0.5)
                time.sleep(float(s.get("after", 0)))
                switched.append([time.monotonic() - start, s["tab"]])

        drivers = [Driver(drive, pane, how.get("steps", [])) for pane, how in panes.items()]
        drivers.append(Driver(switch, plan.get("switches", [])))
        for d in drivers:
            d.start()

        closed: set[str] = set()

        def sample(at: float) -> None:
            for pane, block in blocks.items():
                if pane in closed:
                    continue
                shown = screen_unless_closed(rex, block, panes[pane])
                if shown is None:
                    closed.add(pane)
                    continue
                keep(frames[pane], at, home_paths(shown, root))

        while (now := time.monotonic() - start) <= seconds:
            sample(now)
            time.sleep(max(0.0, every - (time.monotonic() - start - now)))
        for d in drivers:
            d.join(timeout=5)
            if d.is_alive():
                sys.exit(f"{name}: a pane's steps ran past the {seconds}s recording")
            if d.error is not None:
                private = private_words()
                shown = "".join(
                    f"\n--- {pane} ---\n" + printable(kept[-1][1], private)
                    for pane, kept in frames.items()
                    if kept
                )
                sys.exit(f"{name}: a pane's steps failed: {masked(str(d.error), private)}: nothing written; last screens:{shown}")
        time.sleep(SETTLE)
        sample(seconds)

        if empty := [pane for pane, kept in frames.items() if not kept]:
            sys.exit(f"{name}: no screen of pane {', '.join(empty)} before it closed or the recording ended: nothing written")

        private = private_words()
        for pane, kept in frames.items():
            for at, text in kept:
                if found := leaks(text, private):
                    print(f"--- {pane} at {at}s, hidden ---\n{printable(text, private)}", file=sys.stderr)
                    sys.exit(f"{name}: pane {pane} at {at}s " + "; ".join(found) + ": nothing written")

        pace = plan.get("pace")
        if pace:
            tab_of = {p["pane"]: tab for tab, row in enumerate(views_of(spec)) for p in row}
            frames, switched, seconds = paced(frames, switched, pace, tab_of)
        else:
            seconds = scene_end(seconds, switched, SETTLE)

        frames = {p: from_zero(kept) for p, kept in frames.items()}
        out = {k: spec[k] for k in SHOWN if k in spec}
        if "tabs" in spec.get("layout", {}):
            switches = [[0.0, int(spec.get("activeTab", 0))], *switched]
            out["switches"] = switches
            for tab, row in enumerate(views_of(spec)):
                for p in row:
                    frames[p["pane"]] = trim_hidden(frames[p["pane"]], shown_spans(switches, tab, seconds))
        out["name"] = name
        out["seconds"] = seconds
        out["panes"] = {
            pane: {"cols": how["cols"], "rows": how["rows"], "frames": frames[pane]}
            for pane, how in panes.items()
        }
    finally:
        with stops_held():
            prompts.stop.set()
            clean_up(root, rex, proc, name)
    # Only now: a recording that failed or was stopped, also while its
    # processes were stopped, leaves the scene as it was.
    OUT.mkdir(parents=True, exist_ok=True)
    path = OUT / f"{name}.json"
    write_scene(path, json.dumps(out, ensure_ascii=False, indent=1) + "\n")
    return path


def write_scene(path: Path, text: str) -> None:
    """Puts `text` at `path` in one step: a stop or a full disk half way
    leaves the scene that was there."""
    staged = path.with_name(f".{path.name}.new")
    try:
        staged.write_text(text, encoding="utf-8")
        os.replace(staged, path)
    finally:
        staged.unlink(missing_ok=True)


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
    # Stopped (kitchn job stop sends TERM), a recording still stops its
    # server and agents and removes its root.
    signal.signal(signal.SIGTERM, lambda *_: sys.exit("stopped: an unfinished recording writes nothing"))
    for name in sys.argv[2:]:
        if not (HERE / f"{name}.json").is_file():
            known = sorted(p.stem for p in HERE.glob("*.json"))
            sys.exit(f"no scene {name}; known: {', '.join(known)}")
        print(record(kitchn, name))


if __name__ == "__main__":
    main()
