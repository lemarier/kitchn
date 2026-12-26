#!/usr/bin/env python3
"""A fake `claude` / `codex` for kitchn's end-to-end tests.

It reads the brief it is given and follows the first rule in `agents.json`
(next to it) whose `when` text the brief contains (and, for a rule with
`args`, whose command line contains that text too); with none, an
interactive agent goes idle and a headless one answers "Verdict: approve".
Every run is logged to `agents.jsonl` with its brief, so tests can assert
what each agent was told.

A rule with "trust" makes an interactive agent ask whether to trust its
folder before anything else, as both agents do: `true` names the repository's
main checkout, a path names that folder instead. It waits for the keys, logs
the option taken to `trusted.jsonl`, saves a yes in the agent's own settings
under HOME (and does not ask again), and exits on a no.

A rule with "shaded" draws an interactive agent's prompt as Codex does on a
terminal that tells it its background colour: on a band of its own, with no
rules, under a sent message drawn the same way.

Steps of a rule's `do` list, in order:
  {"commit": "<file>"}            write the file and commit it; "message"
                                  replaces the usual one
  {"write": "<file>", "text": "..."}  write the file (folders made), no commit
  {"report": "done"}              write .kr-report.md naming the head
  {"kitchn": ["ping", "..."]}     run kitchn (KR_TASK comes from the tab;
                                  "{task}" in a word stands for it)
  {"kitchn": [...], "hooked": true}  the same as a tool call, between
                                  `kitchn hook pre` and `kitchn hook post`
  {"kitchn": [...], "cleared": true}  run it without KR_TASK and REX_BLOCK,
                                  as an agent hiding who it is; its exit code
                                  and output go to `cleared.jsonl`; "{file:<name>}"
                                  in a word stands for the text of the file
                                  `<name>` next to agents.json
  {"stop": "<message>"}           end a turn with this last message: run
                                  `kitchn hook stop` and log its answer to
                                  `stops.jsonl`; "continuing": true passes
                                  stop_hook_active, as on the stop after a
                                  hook sent the agent back
  {"context": <percent>}          report how full the context is, as Claude
                                  Code gives it to its status line
  {"compacted": true}             the session start that follows a compaction:
                                  run `kitchn hook start` with source compact
                                  and log its output to `compactions.jsonl`
  {"subagent": "<id>", "kind": "Explore", "command": "<line>",
   "last": "<message>"}           a subagent of the agent's own: its start,
                                  one command it runs (pre and post carry its
                                  id, as Claude Code's and Codex's do) and its
                                  stop with its last message, each through
                                  `kitchn hook`; outputs go to `subagents.jsonl`
  {"login_shell": "<script>"}     run it as the agent's own commands run, in
                                  a login shell; its output goes to
                                  `shells.jsonl` with the task
  {"child": <seconds>}            leave a `sleep` running in the worktree
  {"await": "<name>"}             stay in this step until the file `<name>`
                                  is next to agents.json
  {"status": "idle"}              report a program status (OSC 7501)
  {"screen": "<text>"}            print a screen that covers the prompt, such
                                  as a dialog; the prompt is drawn again
                                  after the next step
  {"resume_question": true}       once someone looked at the prompt, ask how to resume the conversation, as
                                  Claude Code does: down moves the choice,
                                  enter takes it; the option taken goes to
                                  `resumed.jsonl`
  {"result": "<text>"}            a headless agent's final message (Codex
                                  with --json also reports a turn's usage)
  {"print": "<text>"}             print a line (a headless agent's log)
  {"exit": 0}                     stop now; a headless agent that exits
                                  non-zero writes no result
When it ends in a pane, its exit code goes to the pane's `exit` file, which
the fake Rex reports as the pane's last exit.
An interactive agent draws its prompt after each step. One that has not
exited reports idle and stays until its
pane closes, as a `sleep` whose argv[0] is the agent's name.
"""

import fcntl
import functools
import json
import os
import re
import shlex
import subprocess
import sys
import time
import shutil

HERE = os.path.dirname(os.path.abspath(__file__))
# Its wrapper (`claude` or `codex`) names it.
NAME = os.environ["FAKE_AGENT"]


def log(entry, name="agents.jsonl"):
    with open(os.path.join(HERE, "agents.lock"), "w") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        with open(os.path.join(HERE, name), "a") as f:
            f.write(json.dumps(entry) + "\n")


def hook(phase, payload):
    """Runs `kitchn hook <phase>` as the agent would, with `payload` on
    stdin; its stdout."""
    return subprocess.run(
        [os.environ["E2E_KITCHN"], "hook", phase],
        input=json.dumps(payload),
        capture_output=True,
        text=True,
        check=True,
    ).stdout


def read_here(match):
    """The text of the file a `{file:<name>}` word names, next to agents.json."""
    with open(os.path.join(HERE, match.group(1))) as f:
        return f.read().strip()


def run_kitchn(args, hooked):
    """Runs kitchn; `hooked`, as a tool call the agent's hooks log."""
    task = os.environ.get("KR_TASK", "")
    argv = [os.environ["E2E_KITCHN"], *(a.replace("{task}", task) for a in args)]
    call = {"tool_use_id": f"toolu_{os.getpid()}_{time.monotonic_ns()}",
            "tool_input": {"command": shlex.join(argv)}}
    if hooked:
        hook("pre", call)
    subprocess.run(argv, check=True)
    if hooked:
        hook("post", call)


def rules():
    try:
        with open(os.path.join(HERE, "agents.json")) as f:
            return json.load(f)
    except FileNotFoundError:
        return []


def git(*args):
    return subprocess.run(
        ["git", *args], check=True, capture_output=True, text=True
    ).stdout.strip()


def status(state):
    sys.stdout.write(f"\x1b]7501;state={state}\x1b\\")
    sys.stdout.flush()


@functools.cache
def stdin_brief():
    """A headless agent's brief, which it gets on stdin."""
    return sys.stdin.read()


def parse(argv):
    """(mode, brief, cwd, out) from the agent's command line."""
    if NAME == "codex" and argv[:1] == ["exec"]:
        cwd = argv[argv.index("-C") + 1]
        out = argv[argv.index("-o") + 1]
        return "headless", stdin_brief(), cwd, out
    if NAME == "claude" and "-p" in argv:
        return "headless", stdin_brief(), os.getcwd(), None
    brief = argv[argv.index("--") + 1] if "--" in argv else ""
    return "interactive", brief, os.getcwd(), None


PROMPT = "\n{rule}\n{mark}\u00a0\n{rule}\n  ⏵⏵ auto mode on (shift+tab to cycle)\n"


# Whether the rule followed is "shaded".
SHADED = False


def band(row):
    """`row` across the pane, on the background Codex shades its box with."""
    return f"\x1b[0m\x1b[48;2;65;69;76m{row}{' ' * 40}\x1b[0m\n"


def draw_prompt():
    """The agent's empty prompt, as it draws it at the bottom of its pane."""
    mark = "❯" if NAME == "claude" else "›"
    if SHADED:
        sent = band("") + band(f"{mark} an earlier message") + band("")
        field = f"\x1b[1m{mark}\x1b[22m \x1b[2mAsk Codex to do anything\x1b[22m"
        print("\n" + sent + "\n• Done.\n\n" + band("") + band(field) + band("")
              + "  GPT-6-Sol high · /work/acme", flush=True)
        return
    print(PROMPT.format(rule="─" * 60, mark=mark), flush=True)


RESUME = ["Resume from summary (instant, recommended)", "Resume full session as-is",
          "Don't ask again"]


def resume_question():
    """Asks how to resume until enter takes an option. As Claude Code can,
    it draws an empty prompt first: the question comes only once a capture
    showed that prompt."""
    looked = os.path.join(os.environ["FAKE_REX_PANE"], "looked")
    while not os.path.exists(looked) and os.path.isdir(HERE):
        time.sleep(0.02)
    keys = os.path.join(os.environ["FAKE_REX_PANE"], "keys")
    at, seen = 0, 0
    while True:
        print("\n" + "─" * 60 + "\n Resuming the full session uses a lot of your usage limits.\n")
        for n, option in enumerate(RESUME):
            print((" ❯ " if n == at else "   ") + option)
        print("\n enter to confirm · esc to cancel", flush=True)
        while True:
            try:
                with open(keys) as f:
                    pressed = f.read().split()
            except FileNotFoundError:
                pressed = []
            if len(pressed) > seen or not os.path.isdir(HERE):
                break
            time.sleep(0.05)
        if len(pressed) <= seen:
            return
        key, seen = pressed[seen], seen + 1
        if key == "down":
            at = (at + 1) % len(RESUME)
        elif key == "enter":
            log({"task": os.environ.get("KR_TASK", ""), "chose": RESUME[at]}, "resumed.jsonl")
            return


def pressed_key(seen):
    """The pane's key after the first `seen`; None once the test is over."""
    keys = os.path.join(os.environ["FAKE_REX_PANE"], "keys")
    while os.path.isdir(HERE):
        try:
            with open(keys) as f:
                pressed = f.read().split()
        except FileNotFoundError:
            pressed = []
        if len(pressed) > seen:
            return pressed[seen]
        time.sleep(0.05)
    return None


def trusts(folder):
    """Whether the agent's own settings trust `folder`."""
    try:
        if NAME == "claude":
            with open(os.path.expanduser("~/.claude.json")) as f:
                return folder in json.load(f)["projects"]
        with open(os.path.expanduser("~/.codex/config.toml")) as f:
            return f'[projects."{folder}"]' in f.read()
    except FileNotFoundError:
        return False


def save_trust(folder):
    if NAME == "claude":
        with open(os.path.expanduser("~/.claude.json"), "w") as f:
            json.dump({"projects": {folder: {"hasTrustDialogAccepted": True}}}, f)
        return
    os.makedirs(os.path.expanduser("~/.codex"), exist_ok=True)
    with open(os.path.expanduser("~/.codex/config.toml"), "a") as f:
        f.write(f'[projects."{folder}"]\ntrust_level = "trusted"\n')


def trust_question(named, cwd):
    """Asks whether to trust the folder until enter takes an option; whether
    that was yes."""
    main = os.path.dirname(git("-C", cwd, "rev-parse", "--path-format=absolute",
                               "--git-common-dir"))
    folder = main if named is True else named
    if trusts(folder):
        return True
    linked = os.path.realpath(cwd) != os.path.realpath(main)
    if NAME == "claude":
        what = "repository" if linked else "folder"
        options, at = ["No, exit", f"Yes, I trust this {what}"], 0
        text = (["─" * 60, f" Trust this {what}?", "", f" │ {folder}"]
                + ([f" │ Opened from {cwd}"] if linked else [])
                + ["", " Files here can run code without asking. Learn more", ""])
        mark, foot = " ❯ ", " enter to confirm · esc to cancel"
    else:
        options, at = ["1. Trust and continue", "2. Back to Agent Command Center"], 0
        note = ["", "  Note: You’re in a subdirectory of a Git project. Trusting will apply to the",
                "  repository root:", f"  {folder}"]
        text = (["  Folder access", f"  {cwd if linked else folder}"]
                + (note if linked else [])
                + ["", "  Trust this folder? Codex can read, edit, and run files here.", ""])
        mark, foot = "› ", "  enter continue · esc back · ⌃c quit"
    seen = 0
    while True:
        print("\n" + "\n".join(text))
        for n, option in enumerate(options):
            print((mark if n == at else " " * len(mark)) + option)
        print("\n" + foot, flush=True)
        key, seen = pressed_key(seen), seen + 1
        if key is None:
            return False
        if key == "down":
            at = (at + 1) % len(options)
        elif key == "enter":
            log({"task": os.environ.get("KR_TASK", ""), "agent": NAME,
                 "folder": folder, "chose": options[at]}, "trusted.jsonl")
            yes = "rust" in options[at]
            if yes:
                save_trust(folder)
            return yes


def self_check(brief):
    """The report's Self-check field: one answer per `- **Label**:` question
    of the brief, so the fake reads the questions as a cook would."""
    labels = [l[4:].split("**:")[0] for l in brief.splitlines()
              if l.startswith("- **") and "**:" in l]
    return "Self-check:\n" + "".join(f"- {l}: checked (fake agent)\n" for l in labels)


def step(action, cwd, result, brief=""):
    if "commit" in action:
        path = os.path.join(cwd, action["commit"])
        with open(path, "a") as f:
            f.write(f"{NAME} was here\n")
        git("-C", cwd, "add", action["commit"])
        message = action.get("message", f"feat: add {action['commit']}")
        git("-C", cwd, "commit", "-q", "-m", message)
    elif "write" in action:
        path = os.path.join(cwd, action["write"])
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w") as f:
            f.write(action["text"])
    elif "report" in action:
        head = git("-C", cwd, "rev-parse", "HEAD")
        with open(os.path.join(cwd, ".kr-report.md"), "w") as f:
            f.write(
                f"Outcome: {action['report']}\nHead: {head}\n"
                "Acceptance: met\nChecks: none (fake agent)\n"
                + self_check(brief)
            )
    elif "kitchn" in action:
        if action.get("cleared"):
            env = {k: v for k, v in os.environ.items() if k not in ("KR_TASK", "REX_BLOCK")}
            words = [re.sub(r"\{file:([\w.-]+)\}", read_here, a) for a in action["kitchn"]]
            ran = subprocess.run([os.environ["E2E_KITCHN"], *words],
                                 env=env, capture_output=True, text=True)
            log({"code": ran.returncode, "stdout": ran.stdout, "stderr": ran.stderr},
                "cleared.jsonl")
        else:
            run_kitchn(action["kitchn"], action.get("hooked", False))
    elif "login_shell" in action:
        shell = shutil.which("zsh") or shutil.which("bash")
        ran = subprocess.run([shell, "-lc", action["login_shell"]], capture_output=True, text=True)
        log({"task": os.environ.get("KR_TASK", ""), "out": ran.stdout.strip(), "err": ran.stderr},
            "shells.jsonl")
    elif "stop" in action:
        continuing = action.get("continuing", False)
        out = hook("stop", {"hook_event_name": "Stop",
                            "stop_hook_active": continuing,
                            "last_assistant_message": action["stop"]})
        log({"task": os.environ.get("KR_TASK", ""), "message": action["stop"],
             "continuing": continuing, "output": out}, "stops.jsonl")
    elif "context" in action:
        window = {"context_window_size": 1000000, "used_percentage": action["context"],
                  "current_usage": {"input_tokens": 10, "cache_read_input_tokens": 250000}}
        subprocess.run([os.environ["E2E_KITCHN"], "statusline"],
                       input=json.dumps({"context_window": window}),
                       capture_output=True, text=True, check=True)
    elif "compacted" in action:
        out = hook("start", {"hook_event_name": "SessionStart", "source": "compact"})
        log({"task": os.environ.get("KR_TASK", ""), "output": out}, "compactions.jsonl")
    elif "subagent" in action:
        sub = {"agent_id": action["subagent"], "agent_type": action.get("kind", "")}
        call = {**sub, "tool_use_id": f"toolu_{os.getpid()}_{time.monotonic_ns()}",
                "tool_input": {"command": action.get("command", "true")}}
        outs = [
            hook("subagent-start", {"hook_event_name": "SubagentStart", **sub}),
            hook("pre", call),
            hook("post", call),
            hook("subagent-stop", {"hook_event_name": "SubagentStop", **sub,
                                   "stop_hook_active": False,
                                   "agent_transcript_path": f"/fake/subagents/{action['subagent']}.jsonl",
                                   "last_assistant_message": action.get("last", "")}),
        ]
        log({"task": os.environ.get("KR_TASK", ""), "id": action["subagent"],
             "outputs": outs}, "subagents.jsonl")
    elif "child" in action:
        # Left running in the background, as `cmd &` from a shell: the shell
        # ends at once and the child's parent becomes init, which reaps it.
        subprocess.run(
            ["sh", "-c", f"sleep {int(action['child'])} &"],
            cwd=cwd,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
    elif "await" in action:
        # Until the test says so, or its kitchen is gone.
        while os.path.isdir(HERE) and not os.path.exists(os.path.join(HERE, action["await"])):
            time.sleep(0.05)
    elif "status" in action:
        status(action["status"])
    elif "result" in action:
        result.append(action["result"])
    elif "screen" in action:
        print(action["screen"], flush=True)
    elif "resume_question" in action:
        resume_question()
    elif "print" in action:
        print(action["print"], flush=True)
    elif "exit" in action:
        return action["exit"]
    return None


def finish_headless(result, out):
    text = "\n".join(result) or "Verdict: approve\nNo findings."
    if out:
        with open(out, "w") as f:
            f.write(text + "\n")
        if "--json" in sys.argv[1:]:
            # `codex exec --json`: its turn's usage, as Codex reports it.
            usage = {"input_tokens": 1200, "cached_input_tokens": 200, "output_tokens": 90}
            print(json.dumps({"type": "turn.completed", "usage": usage}))
            sys.stdout.flush()
        return
    print(json.dumps({"type": "assistant", "message": {"content": [{"type": "text", "text": text}]}}))
    print(json.dumps({"type": "result", "result": text}))
    sys.stdout.flush()


def main():
    mode, brief, cwd, out = parse(sys.argv[1:])
    line = " ".join(sys.argv[1:])
    rule = next(
        (r for r in rules() if r["when"] in brief and r.get("args", "") in line), None
    )
    log(
        {
            "agent": NAME,
            "argv": sys.argv[1:],
            "mode": mode,
            "task": os.environ.get("KR_TASK", ""),
            "cwd": cwd,
            "rule": rule["when"] if rule else None,
            "subagent_cap": os.environ.get("CLAUDE_CODE_MAX_CONCURRENT_SUBAGENTS"),
            "brief": brief,
        }
    )
    global SHADED
    SHADED = bool(rule and rule.get("shaded"))
    if mode == "interactive":
        if rule and rule.get("trust") and not trust_question(rule["trust"], cwd):
            return 1
        draw_prompt()
        # Its brief is its first prompt: a turn, as both agents run it.
        if brief and os.environ.get("KR_TASK"):
            hook("prompt", {"hook_event_name": "UserPromptSubmit"})
    result = []
    for action in rule["do"] if rule else []:
        code = step(action, cwd, result, brief)
        if code is not None:
            if mode == "headless" and code == 0:
                finish_headless(result, out)
            return code
        if mode == "interactive" and "screen" not in action:
            draw_prompt()
    if mode == "headless":
        finish_headless(result, out)
        return 0
    draw_prompt()
    status("idle")
    # Its session-start hook, as Claude Code runs it (Codex has none): a
    # sous-chef's records its pane. A failing hook does not stop the agent.
    if NAME == "claude":
        subprocess.run(
            [os.environ["E2E_KITCHN"], "hook", "start"],
            input=json.dumps({"hook_event_name": "SessionStart"}),
            capture_output=True,
            text=True,
        )
    # A sous-chef runs what the test asks it to (`rex fake-serve`), as its
    # child: the pane's process keeps this pid through the exec below.
    if os.environ.get("KR_TASK", "").endswith("-sous"):
        subprocess.Popen([os.path.join(HERE, "rex"), "fake-serve"], cwd=HERE,
                         stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                         stderr=subprocess.DEVNULL)
    # Idle until its pane closes, as a process named like the agent. By its
    # path: macOS hides the environment of its own programs, and the clean-up
    # finds the kitchen's processes by its folder.
    os.execv(shutil.which("sleep"), [os.path.join(HERE, NAME), "86400"])


def ended(code):
    """Records the exit code in the pane, as Rex keeps a pane's last exit."""
    pane = os.environ.get("FAKE_REX_PANE")
    if pane and mode_is_pane():
        with open(os.path.join(pane, "exit"), "w") as f:
            f.write(str(code or 0))
    return code


def mode_is_pane():
    """Whether this agent is the pane's own program (not one a headless
    runner started inside it)."""
    return parse(sys.argv[1:])[0] == "interactive"


if __name__ == "__main__":
    sys.exit(ended(main()))
