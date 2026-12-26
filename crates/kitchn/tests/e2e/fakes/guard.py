"""Ends what a test process that was killed left running.

A killed test process drops no kitchen, so nothing stops its fake agents,
its panes and its watcher. This waits, in a session of its own so that what
kills the tests does not kill it, until that process is gone. It then kills
its kitchens' processes.

The tests hold `<fifo>` open for writing as long as they live, and nothing
they start inherits that end: its end of file says they are gone, whether or
not their parent collected them.

usage: guard.py <fifo> <pid of the test process>
It returns at once, and waits in the background.
"""

import os
import re
import signal
import subprocess
import sys
import time

FIFO, TESTS = sys.argv[1], int(sys.argv[2])
# What marks a kitchen's process. Naming its folder does not: a shell or an
# agent of the owner's may. It has the tests' pid in its environment
# (`Kitchen::base_env`), or, where macOS hides that of its own programs, runs
# as a program of a kitchen (an agent at rest) or is a job's shell.
MARK = f"E2E_HARNESS_PID={TESTS}"
FOLDER = rf"/\S*/e2e-{TESTS}-\w+"
PROGRAM = re.compile(rf"{FOLDER}/fakes/\w+( |$)")
JOB_SHELL = "/bin/sh -c trap '' HUP; "
JOB = re.compile(rf"{FOLDER}/kr/jobs/[0-9a-f-]+\.exit")
EXIT_FILE = re.compile(r"\S*/jobs/[0-9a-f-]+\.exit(?= |$)")
# The group the tests run in, a shell's perhaps: never killed whole.
TESTS_GROUP = os.getpgid(TESTS)


def listed(options):
    """Each process that runs: {pid: (group, words)}."""
    ps = subprocess.run(["ps", options, "-o", "pid=,pgid=,stat=,command="],
                        capture_output=True, timeout=10, check=True)
    rows = (line.split(None, 3) for line in ps.stdout.decode("utf-8", "replace").splitlines())
    return {int(r[0]): (int(r[1]), r[3]) for r in rows
            if len(r) == 4 and not r[2].startswith("Z")}


def job_shell(command):
    """Whether it is the shell of a kitchen's job. Its own exit file comes
    first; the job's command, after it, may name another's."""
    own = EXIT_FILE.search(command) if command.startswith(JOB_SHELL) else None
    return bool(own and JOB.fullmatch(own.group()))


def left():
    """The (pid, group) of each process of the kitchens; None when `ps`
    could not say."""
    mac = sys.platform == "darwin"
    try:
        plain = listed("-axww" if mac else "axww")
        full = listed("-axEww" if mac else "axeww")
    except (OSError, subprocess.SubprocessError):
        return None
    found = []
    for pid, (group, words) in full.items():
        command = plain.get(pid, (0, ""))[1].rstrip()
        # Not the same process in both lists: seen again in the next ones.
        if not command or not words.startswith(command):
            continue
        # The environment follows the arguments: what they say is no mark.
        env = words[len(command):].split()
        if MARK in env or PROGRAM.match(command) or job_shell(command):
            found.append((pid, group))
    return found


def kill(pid, group):
    """Kills a kitchen's process, and with it the group it leads: all that
    is in one was started from it."""
    try:
        if pid == group != TESTS_GROUP:
            os.killpg(group, signal.SIGKILL)
        else:
            os.kill(pid, signal.SIGKILL)
    except OSError:  # It ended meanwhile.
        pass


# Without waiting for a writer: tests already gone read as gone.
tests = os.open(FIFO, os.O_RDONLY | os.O_NONBLOCK)
os.set_blocking(tests, True)
os.setsid()
if os.fork():
    os._exit(0)
os.chdir("/")
while os.read(tests, 1):
    pass
# Until nothing is left, twice in a row: `ps` can miss a process started as
# it lists. Bounded, should one never end.
clear, until = 0, time.monotonic() + 60
while clear < 2 and time.monotonic() < until:
    found = left()
    for pid, group in found or []:
        kill(pid, group)
    clear = clear + 1 if found == [] else 0
    time.sleep(0.2)
