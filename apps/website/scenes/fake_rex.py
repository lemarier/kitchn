"""A stand-in for the rex CLI and its server, for test_record.py.

The test copies it as `rex` beside a `does.json`: `screen` is what every
pane shows, `listens` whether the server ever opens its socket, and `on`
what else a command does, such as {"capture": "stop"}: send the recorder
TERM, as `kitchn job stop` does."""

import fcntl
import json
import os
import signal
import sys
from pathlib import Path

BIN = Path(sys.argv[0]).parent
DOES = json.loads((BIN / "does.json").read_text(encoding="utf-8"))


def act(command: str, root: Path) -> None:
    action = DOES.get("on", {}).get(command)
    if action == "stop":
        os.kill(os.getppid(), signal.SIGTERM)
    elif action == "exit":
        sys.exit("no room")
    elif action == "replace login":
        login = root / ".codex" / "auth.json"
        login.unlink()
        login.write_text("{}", encoding="utf-8")


def serve(root: Path) -> None:
    """Holds a lock for as long as this server lives."""
    lock = open(BIN / "server.lock", "w", encoding="utf-8")  # noqa: SIM115: held until exit
    fcntl.flock(lock, fcntl.LOCK_EX)
    (BIN / "server.pid").write_text(str(os.getpid()), encoding="utf-8")
    act("server run", root)
    if DOES.get("listens", True):
        (root / "rex.sock").touch()
    while True:
        signal.pause()


def main() -> None:
    args = sys.argv[1:]
    if args[:2] == ["server", "run"]:
        serve(Path(args[args.index("--listen") + 1].removeprefix("unix://")).parent)
    root = Path(args[1].removeprefix("unix://")).parent
    args = args[3:]
    if not (root / "rex.sock").exists():
        sys.exit("no server")
    command = " ".join(args[:2]) if args[0] in ("block", "server") else args[0]
    act(command, root)
    if command == "ls":
        print(json.dumps({"sessions": [{"label": "acme"}]}))
    elif command == "block ls":
        print(json.dumps({"blocks": [{"block_id": "block:1", "label": "board"}]}))
    elif command == "capture":
        print(DOES.get("screen", ""))
    elif command == "server stop":
        os.kill(int((BIN / "server.pid").read_text(encoding="utf-8")), signal.SIGTERM)


main()
