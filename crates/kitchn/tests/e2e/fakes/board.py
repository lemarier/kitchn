"""Runs `kitchn board <project>` in a terminal of its own, opens a view
by its keys (System's, `u`, unless `key` names others) and waits until it draws `text`: exit 0, else 1 with what it drew.
Spaces are left out on both sides: the board draws only the cells that
changed, so a blank is often a cursor move.

usage: board.py <kitchn> <project> <text> [key]
"""

import fcntl
import os
import pty
import re
import select
import signal
import struct
import sys
import termios
import time

kitchn, project, text = sys.argv[1:4]
key = sys.argv[4] if len(sys.argv) > 4 else "u"
want = "".join(text.split())
pid, tty = pty.fork()
if pid == 0:
    os.environ["TERM"] = "xterm-256color"
    os.execv(kitchn, [kitchn, "board", project])
fcntl.ioctl(tty, termios.TIOCSWINSZ, struct.pack("HHHH", 60, 220, 0, 0))
os.kill(pid, signal.SIGWINCH)

raw, asked, shown = b"", False, ""
until = time.monotonic() + 30
while time.monotonic() < until and want not in shown:
    if not select.select([tty], [], [], 0.2)[0]:
        continue
    try:
        got = os.read(tty, 65536)
    except OSError:  # The board ended.
        break
    if not got:
        break
    raw += got
    # It reads keys once it has drawn something.
    if not asked:
        os.write(tty, key.encode())
        asked = True
    plain = re.sub(r"\x1b(\[[0-?]*[ -/]*[@-~]|\][^\x07\x1b]*(\x07|\x1b\\))", "", raw.decode("utf-8", "replace"))
    shown = "".join(plain.split())
try:
    os.kill(pid, signal.SIGKILL)
except ProcessLookupError:
    pass
# First: macOS can hold a killed process in its exit until its terminal,
# with output nobody read, is closed.
os.close(tty)
os.waitpid(pid, 0)
if want not in shown:
    print(shown[-4000:])
    sys.exit(1)
