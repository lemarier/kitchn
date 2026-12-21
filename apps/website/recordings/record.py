#!/usr/bin/env python3
"""Records `kitchn board --demo` as asciicast v2 files for the website.

Each scene runs the demo board in a pseudo-terminal of a fixed size and
types a fixed script of keys. The timestamps in the cast come from the
script, not the wall clock: the recorder waits for the board to finish
drawing after each key, then stamps everything it drew at the script's
time. The demo house is made up and its clock frozen, so a rerun writes the
same casts on any machine.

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
    ),
)


def is_tick(chunk: bytes) -> bool:
    """Whether `chunk` only restyles or places the cursor: what the board
    flushes on a tick that changed nothing on screen."""
    return not TICK_PARTS.sub(b"", chunk)


def read_until_quiet(fd: int) -> bytes:
    """Everything the board draws until it has drawn nothing for a moment.

    Ticks count as quiet. Only the last tick is kept, for where it leaves
    the cursor, so that a capture does not depend on how many it spanned.
    """
    drawn = bytearray()
    last_tick = b""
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
        if is_tick(chunk):
            last_tick = chunk
        else:
            drawn += chunk
            last_tick = b""
            last_drawn = time.monotonic()
    return bytes(drawn) + last_tick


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


def record(kitchn: str, scene: Scene, out_dir: Path) -> Path:
    """Plays `scene` against the demo board and writes its cast."""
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
    header = {
        "version": 2,
        "width": scene.cols,
        "height": scene.rows,
        "title": scene.title,
        "env": {"TERM": "xterm-256color", "SHELL": "/bin/sh"},
    }
    path = out_dir / f"{scene.name}.cast"
    with path.open("w", encoding="utf-8", newline="\n") as f:
        f.write(json.dumps(header, ensure_ascii=False) + "\n")
        for at, text in events:
            f.write(json.dumps([at, "o", text], ensure_ascii=False) + "\n")
    # Checked after writing, so that a failed scene's cast can be looked at.
    if os.waitstatus_to_exitcode(status) != 0:
        sys.exit(f"{path}: the board exited with status {status}")
    if clock > MAX_SCENE_SECS:
        sys.exit(f"{path}: plays {clock:.1f}s, over {MAX_SCENE_SECS}s")
    return path


def main() -> None:
    if len(sys.argv) < 3:
        sys.exit(__doc__)
    kitchn, out_dir, wanted = sys.argv[1], Path(sys.argv[2]), set(sys.argv[3:])
    known = {s.name for s in SCENES}
    if unknown := wanted - known:
        sys.exit(f"unknown scenes: {', '.join(sorted(unknown))}; known: {', '.join(sorted(known))}")
    out_dir.mkdir(parents=True, exist_ok=True)
    for scene in SCENES:
        if not wanted or scene.name in wanted:
            print(record(kitchn, scene, out_dir))


if __name__ == "__main__":
    main()
