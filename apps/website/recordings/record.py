#!/usr/bin/env python3
"""Records `kitchn board --demo` as asciicast v2 files for the website.

Each scene runs the demo board in a pseudo-terminal of a fixed size and
types a fixed script of keys. The timestamps in the cast come from the
script, not the wall clock: the recorder waits for the board to finish
drawing after each key, then stamps everything it drew at the script's
time. Redraws that change nothing are folded away, so how the terminal's
reads split the output does not matter. The demo house is made up and its
clock frozen, so a rerun writes the same casts on any machine.

Each scene is recorded twice. Its cast is replaced only when both runs are
byte-identical, the board quit cleanly, the scene fits its time budget and
its last frame shows the scene's expected text; otherwise the candidate is
left in the system's temporary folder and the old cast stays.

Usage: record.py KITCHN_BINARY OUTPUT_DIR [SCENE ...]
"""

from __future__ import annotations

import codecs
import fcntl
import json
import os
import pty
import re
import select
import signal
import struct
import sys
import tempfile
import termios
import time
from dataclasses import dataclass
from pathlib import Path

# Raw keys as a terminal sends them.
DOWN = "\x1b[B"
UP = "\x1b[A"
TAB = "\t"
ENTER = "\r"

# Escape sequences that restyle (SGR), show or hide the cursor, or move it.
TICK_PARTS = re.compile(rb"\x1b\[(?:[0-9;]*[mH]|\?25[hl])")
# What the board flushes after every draw, and alone on a tick that changed
# nothing: a style reset, then the cursor hidden, or shown and placed. The
# two forms are matched exactly, so a tick never takes the next frame's own
# first cursor move with it.
TICK = rb"\x1b\[39m\x1b\[49m\x1b\[59m\x1b\[0m(?:\x1b\[\?25l|\x1b\[\?25h\x1b\[[0-9]+;[0-9]+H)"
TICK_RUN = re.compile(rb"(?:" + TICK + rb"){2,}")
LEADING_TICKS = re.compile(rb"^(?:" + TICK + rb")+")
LAST_TICK = re.compile(TICK + rb"$")
# Any escape sequence, for reading a frame's text.
ESCAPES = re.compile(r"\x1b\[[0-9;?]*[A-Za-z]")
# A frame is done when the board writes nothing for this long.
QUIET_SECS = 0.4
# A board that is still drawing after this long fails the recording.
DRAW_LIMIT_SECS = 10.0
# A board that has not quit this long after its quit keys fails.
EXIT_LIMIT_SECS = 5.0
# Longest a scene may play, per the website's budget.
MAX_SCENE_SECS = 30.0


@dataclass(frozen=True)
class Key:
    """Sends `keys`, then holds the frame for `hold` seconds."""

    keys: str
    hold: float


@dataclass(frozen=True)
class Scene:
    """One cast: a title, a terminal size, and the keys typed into it."""

    name: str
    title: str
    cols: int
    rows: int
    opening_hold: float
    steps: tuple[Key, ...]
    # Text the scene's last drawn frame must contain, as `frame_text` reads it.
    expect: str
    # Typed after the cast ends: Ctrl-C quits every view but Setup, which
    # Tab leaves first.
    quit: str = "\x03"


SCENES = (
    Scene(
        name="tasks",
        title="kitchn board: the Tasks view",
        cols=120,
        rows=32,
        opening_hold=2.5,
        steps=(
            # `f` twice shows everything, settled work included.
            Key("f", 0.6),
            Key("f", 1.5),
            # Walk down the lanes: needs you, working, settled.
            *(Key(DOWN, 0.75) for _ in range(12)),
            # Back to the default filter, which focuses the first question:
            # its detail shows beside the list, with what a yes would push.
            Key("f", 5.5),
        ),
        expect="what a yes sends",
    ),
    Scene(
        name="answer",
        title="kitchn board: answering a question",
        cols=120,
        rows=32,
        opening_hold=1.5,
        steps=(
            Key(TAB, 1.0),
            Key(TAB, 3.0),
            Key(DOWN, 1.2),
            Key(UP, 1.5),
            # Enter opens the confirm box; a second Enter sends the answer.
            Key(ENTER, 3.0),
            Key(ENTER, 3.5),
        ),
        expect="demo: would answer Q3",
    ),
    Scene(
        name="setup",
        title="kitchn board: Setup and the model picker",
        cols=120,
        rows=32,
        opening_hold=1.5,
        steps=(
            Key(TAB * 4, 2.5),
            # Down to the commis's station and open its model picker.
            *(Key(DOWN, 0.5) for _ in range(6)),
            Key(ENTER, 2.0),
            Key(DOWN, 0.8),
            Key(DOWN, 1.5),
            Key(ENTER, 2.5),
            # Ctrl-S saves; the demo only says what it would write.
            Key("\x13", 3.5),
        ),
        expect="demo: would save the settings",
        quit=TAB + "\x03",
    ),
    Scene(
        name="phone",
        title="kitchn board on a phone (44 columns)",
        cols=44,
        rows=36,
        opening_hold=2.5,
        steps=(
            Key(TAB, 2.0),
            Key(TAB, 2.5),
            Key(TAB, 2.0),
            Key(TAB, 2.5),
            Key(TAB, 2.5),
        ),
        expect="NEEDS YOU",
    ),
)


def is_tick(chunk: bytes) -> bool:
    """Whether `chunk` only restyles or places the cursor: what the board
    flushes on a tick that changed nothing on screen. Used only to tell when
    drawing has stopped, never to decide what a cast keeps."""
    return not TICK_PARTS.sub(b"", chunk)


def fold_ticks(raw: bytes) -> bytes:
    """`raw` without the redraws that changed nothing.

    Works on a whole capture, not on single reads, so the result does not
    depend on how the terminal split the output. A run of ticks keeps only
    its last, which leaves the cursor where the board left it; ticks before
    anything is drawn repeat the state the previous capture ended in and
    are dropped.
    """
    folded = TICK_RUN.sub(lambda m: LAST_TICK.search(m.group(0)).group(0), raw)
    return LEADING_TICKS.sub(b"", folded)


def read_until_quiet(fd: int) -> bytes:
    """Everything the board writes until it has drawn nothing for a moment,
    with its no-change redraws folded away."""
    raw = bytearray()
    start = time.monotonic()
    last_drawn = start
    while time.monotonic() - last_drawn < QUIET_SECS:
        if time.monotonic() - start > DRAW_LIMIT_SECS:
            sys.exit(f"the board kept drawing for over {DRAW_LIMIT_SECS}s")
        ready, _, _ = select.select([fd], [], [], QUIET_SECS)
        if not ready:
            break
        try:
            chunk = os.read(fd, 65536)
        except OSError:
            break
        if not chunk:
            break
        raw += chunk
        if not is_tick(chunk):
            last_drawn = time.monotonic()
    return fold_ticks(bytes(raw))


def wait_for_exit(pid: int) -> int:
    """The board's wait status once it quits; a board that does not quit in
    time is killed and reported."""
    deadline = time.monotonic() + EXIT_LIMIT_SECS
    while time.monotonic() < deadline:
        done, status = os.waitpid(pid, os.WNOHANG)
        if done:
            return status
        time.sleep(0.05)
    os.kill(pid, signal.SIGKILL)
    os.waitpid(pid, 0)
    sys.exit(f"the board did not quit within {EXIT_LIMIT_SECS}s")


def play(kitchn: str, scene: Scene) -> tuple[list[tuple[float, str]], int, float]:
    """Plays `scene` against the demo board: its events, the board's wait
    status, and the scene's length in seconds."""
    pid, fd = pty.fork()
    if pid == 0:
        env = {
            "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
            "HOME": os.environ.get("HOME", "/"),
            "TERM": "xterm-256color",
            "COLORTERM": "truecolor",
            "LANG": "en_US.UTF-8",
            "LC_ALL": "en_US.UTF-8",
        }
        os.execve(kitchn, [kitchn, "board", "--demo"], env)
    fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", scene.rows, scene.cols, 0, 0))
    os.kill(pid, signal.SIGWINCH)

    events: list[tuple[float, str]] = []
    clock = 0.0
    utf8 = codecs.getincrementaldecoder("utf-8")("replace")

    def capture() -> None:
        text = utf8.decode(read_until_quiet(fd))
        if text:
            events.append((round(clock, 3), text))

    # Give the board time to start before the first frame is judged.
    time.sleep(0.5)
    capture()
    clock += scene.opening_hold
    for step in scene.steps:
        os.write(fd, step.keys.encode())
        capture()
        clock += step.hold
    os.write(fd, scene.quit.encode())
    try:
        read_until_quiet(fd)
        status = wait_for_exit(pid)
    finally:
        os.close(fd)
    # Hold the last frame: an empty event at the end gives the cast its length.
    events.append((round(clock, 3), ""))
    return events, status, clock


def render(scene: Scene, events: list[tuple[float, str]]) -> str:
    """The asciicast v2 file for `events`."""
    header = {
        "version": 2,
        "width": scene.cols,
        "height": scene.rows,
        "title": scene.title,
        "env": {"TERM": "xterm-256color", "SHELL": "/bin/sh"},
    }
    lines = [json.dumps(header, ensure_ascii=False)]
    lines += [json.dumps([at, "o", text], ensure_ascii=False) for at, text in events]
    return "\n".join(lines) + "\n"


def frame_text(frame: str) -> str:
    """The words a frame draws. The board skips cells that did not change,
    moving the cursor past them, so each escape reads as a space and runs of
    spaces as one. A skipped letter can make a good frame fail the check,
    never a bad one pass it."""
    return " ".join(ESCAPES.sub(" ", frame).split())


def problem(scene: Scene, events: list[tuple[float, str]], status: int, length: float) -> str | None:
    """Why a recording of `scene` must not replace its cast, if it must not."""
    if os.waitstatus_to_exitcode(status) != 0:
        return f"the board exited with status {status}"
    if length > MAX_SCENE_SECS:
        return f"plays {length:.1f}s, over {MAX_SCENE_SECS}s"
    drawn = [text for _, text in events if text]
    if not drawn:
        return "the board drew nothing"
    if scene.expect not in frame_text(drawn[-1]):
        return f"the last frame does not show {scene.expect!r}"
    return None


def record(kitchn: str, scene: Scene, out_dir: Path) -> Path:
    """Records `scene` twice and replaces its cast if both runs agree and
    pass the checks; exits with the reason otherwise."""
    first, second = (play(kitchn, scene) for _ in range(2))
    cast = render(scene, first[0])
    reason = problem(scene, *first)
    if reason is None and render(scene, second[0]) != cast:
        reason = "two runs drew different casts"
    if reason is not None:
        fd, kept = tempfile.mkstemp(prefix=f"{scene.name}-", suffix=".cast")
        with os.fdopen(fd, "w", encoding="utf-8", newline="\n") as f:
            f.write(cast)
        sys.exit(f"{scene.name}: {reason}; the candidate is in {kept}")
    path = out_dir / f"{scene.name}.cast"
    fd, tmp = tempfile.mkstemp(prefix=f".{scene.name}-", suffix=".tmp", dir=out_dir)
    try:
        with os.fdopen(fd, "w", encoding="utf-8", newline="\n") as f:
            f.write(cast)
        os.replace(tmp, path)
    except BaseException:
        Path(tmp).unlink(missing_ok=True)
        raise
    return path


def main() -> None:
    if len(sys.argv) < 3:
        sys.exit(__doc__)
    kitchn, out_dir, wanted = sys.argv[1], Path(sys.argv[2]), set(sys.argv[3:])
    known = {s.name for s in SCENES}
    if unknown := wanted - known:
        sys.exit(f"unknown scenes: {', '.join(sorted(unknown))}; known: {', '.join(sorted(known))}")
    if not (os.path.isfile(kitchn) and os.access(kitchn, os.X_OK)):
        sys.exit(f"no kitchn executable at {kitchn}")
    out_dir.mkdir(parents=True, exist_ok=True)
    for scene in SCENES:
        if not wanted or scene.name in wanted:
            print(record(kitchn, scene, out_dir))


if __name__ == "__main__":
    main()
