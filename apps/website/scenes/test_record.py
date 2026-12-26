"""Tests for record.py; a whole recording runs on fake_rex.py, never on rex."""

import fcntl
import json
import os
import signal
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

from record import (
    HERE,
    Driver,
    RexError,
    codex_config,
    env_for,
    from_zero,
    home_paths,
    keep,
    last_rows,
    leaks,
    login_unlinked,
    make_home,
    masked,
    needs_codex_login,
    paced,
    pacer,
    prepare,
    printable,
    problems,
    retime,
    scene_end,
    scene_env,
    screen_unless_closed,
    shown_spans,
    stops_held,
    thin,
    trim_hidden,
    unlinked_message,
    write_scene,
)


def scene(**changes):
    spec = {
        "frame": "window",
        "layout": {"row": [{"pane": "board"}]},
        "record": {
            "seconds": 10,
            "panes": {
                "board": {
                    "cols": 80,
                    "rows": 24,
                    "command": ["kitchn", "board", "--demo"],
                    "steps": [{"at": 2, "keys": "\t"}],
                }
            },
        },
    }
    spec.update(changes)
    return spec


class LastRows(unittest.TestCase):
    def test_keeps_the_last_rows_and_joins_with_cr_lf(self):
        self.assertEqual(last_rows("a\r\nb\r\nc\n", 2), "b\r\nc")

    def test_a_short_screen_is_kept_whole(self):
        self.assertEqual(last_rows("only\n", 5), "only")

    def test_reads_bare_line_feeds_too(self):
        self.assertEqual(last_rows("a\nb\nc\n", 2), "b\r\nc")


class Keep(unittest.TestCase):
    def test_a_repeat_of_the_last_frame_is_dropped(self):
        frames = []
        keep(frames, 0.0, "x")
        keep(frames, 0.25, "x")
        keep(frames, 0.5, "y")
        self.assertEqual(frames, [[0.0, "x"], [0.5, "y"]])

    def test_a_blank_screen_before_the_first_frame_is_skipped(self):
        frames = []
        keep(frames, 0.0, "\x1b[0m\r\n  ")
        keep(frames, 1.0, "board")
        keep(frames, 2.0, "")
        self.assertEqual(frames, [[1.0, "board"], [2.0, ""]])

    def test_a_frame_seen_before_but_not_last_is_kept(self):
        frames = [[0.0, "x"], [1.0, "y"]]
        keep(frames, 2.004, "x")
        self.assertEqual(frames[-1], [2.0, "x"])


class Problems(unittest.TestCase):
    def test_the_scenes_in_this_folder_are_sound(self):
        for path in sorted(HERE.glob("*.json")):
            with self.subTest(path.name):
                self.assertEqual(problems(json.loads(path.read_text())), [])

    def test_a_sound_scene_has_none(self):
        self.assertEqual(problems(scene()), [])

    def test_refuses_an_unknown_frame(self):
        self.assertIn("frame must be window or phone", problems(scene(frame="tablet")))

    def test_a_scene_may_stay_dark_but_names_no_other_scheme(self):
        self.assertEqual(problems(scene(scheme="dark")), [])
        self.assertEqual(problems(scene(scheme="light")), ["scheme is dark, or left out to follow the reader's"])

    def test_refuses_a_layout_that_names_an_unrecorded_pane(self):
        found = problems(scene(layout={"row": [{"pane": "board"}, {"pane": "cook"}]}))
        self.assertIn("layout names cook, which is not recorded", found)

    def test_refuses_a_step_past_the_end(self):
        spec = scene()
        spec["record"]["panes"]["board"]["steps"] = [{"at": 12, "keys": "q"}]
        self.assertEqual(len(problems(spec)), 1)

    def test_refuses_a_step_that_types_nothing(self):
        spec = scene()
        spec["record"]["panes"]["board"]["steps"] = [{"at": 1}]
        self.assertIn("pane board: a step at 1 types nothing", problems(spec))

    def test_an_attached_pane_needs_no_command(self):
        spec = scene()
        board = spec["record"]["panes"]["board"]
        del board["command"]
        board["attach"] = {"window": "cook:"}
        board["steps"] = [{"when": "Trust this folder?", "keys": "\r"}]
        self.assertEqual(problems(spec), [])

    def test_a_step_waits_after_its_text(self):
        spec = scene()
        spec["record"]["panes"]["board"]["steps"] = [{"when": "Q1", "after": 6, "keys": "]"}]
        self.assertEqual(problems(spec), [])

    def test_refuses_an_after_without_text_to_wait_for(self):
        spec = scene()
        spec["record"]["panes"]["board"]["steps"] = [{"at": 1, "after": 6, "keys": "]"}]
        self.assertIn("pane board: a step waits `after` seconds only once its `when` text shows", problems(spec))

    def test_refuses_a_negative_after(self):
        spec = scene()
        spec["record"]["panes"]["board"]["steps"] = [{"when": "Q1", "after": -1, "keys": "]"}]
        self.assertEqual(len(problems(spec)), 1)

    def test_refuses_a_pane_with_a_command_and_an_attach(self):
        spec = scene()
        spec["record"]["panes"]["board"]["attach"] = {"block": "board"}
        self.assertIn("pane board: give a command or an attach, not both or neither", problems(spec))

    def test_refuses_an_attach_that_names_nothing(self):
        spec = scene()
        board = spec["record"]["panes"]["board"]
        del board["command"]
        board["attach"] = {"tab": "cook"}
        self.assertIn("pane board: attach names a block or a window label", problems(spec))

    def test_refuses_a_pace_without_a_speed(self):
        spec = scene()
        spec["record"]["pace"] = {"maxGap": 1}
        self.assertIn("pace needs a speed and a maxGap above 0", problems(spec))

    def test_refuses_a_prompt_without_keys(self):
        spec = scene()
        spec["record"]["prompts"] = [{"text": "Trust this folder?"}]
        self.assertIn("each prompt needs its text and the keys that answer it", problems(spec))


class SceneEnv(unittest.TestCase):
    def test_the_scene_has_a_home_of_its_own(self):
        env = scene_env(Path("/tmp/ks-test"))
        self.assertEqual(env["HOME"], "/tmp/ks-test")
        self.assertEqual(env["CODEX_HOME"], "/tmp/ks-test/.codex")
        self.assertEqual(env["GIT_CONFIG_GLOBAL"], "/tmp/ks-test/.gitconfig")
        self.assertEqual(env["TMPDIR"], "/tmp/ks-test/tmp/")
        self.assertEqual((env["USER"], env["LOGNAME"]), ("dana", "dana"))
        self.assertTrue(env["PATH"].startswith("/tmp/ks-test/bin:"))

    def test_nothing_comes_from_the_recorders_environment(self):
        with mock.patch.dict(os.environ, {"GIT_AUTHOR_EMAIL": "pat@corp.test", "REX_BLOCK": "b", "KR_TASK": "t"}):
            env = scene_env(Path("/r"))
        self.assertFalse({"GIT_AUTHOR_EMAIL", "REX_BLOCK", "KR_TASK"} & env.keys())
        self.assertNotIn(str(Path.home()), "".join(env.values()))

    def test_setup_runs_on_the_scratch_server(self):
        env = env_for(Path("/r"), "unix:///r/rex.sock")
        self.assertEqual(env["REX_SERVER"], "unix:///r/rex.sock")
        self.assertEqual(env["HOME"], "/r")


class MakeHome(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        self.addCleanup(self.tmp.cleanup)

    def test_writes_dana_git_and_codex_without_memories(self):
        make_home(self.root, {})
        git = (self.root / ".gitconfig").read_text(encoding="utf-8")
        self.assertIn("email = dana@example.com", git)
        self.assertIn("gpgsign = false", git)
        codex = (self.root / ".codex" / "config.toml").read_text(encoding="utf-8")
        self.assertIn("[features]\nmemories = false", codex)
        self.assertIn(f'[projects."{self.root / "acme-storefront"}"]\ntrust_level = "trusted"', codex)
        self.assertTrue((self.root / "tmp").is_dir())

    def test_links_programs_into_its_bin(self):
        program = self.root / "elsewhere"
        program.write_text("#!/bin/sh\n", encoding="utf-8")
        make_home(self.root, {"codex": str(program)})
        self.assertEqual((self.root / "bin" / "codex").resolve(), program.resolve())

    def test_writes_no_codex_login(self):
        make_home(self.root, {})
        self.assertEqual(sorted(p.name for p in (self.root / ".codex").iterdir()), ["config.toml"])

    def test_links_the_codex_login_and_nothing_else(self):
        login = self.root / "real-auth.json"
        login.write_text("{}", encoding="utf-8")
        make_home(self.root, {}, login)
        auth = self.root / ".codex" / "auth.json"
        self.assertTrue(auth.is_symlink())
        self.assertEqual(auth.readlink(), login)
        self.assertEqual(sorted(p.name for p in (self.root / ".codex").iterdir()), ["auth.json", "config.toml"])
        self.assertFalse(login_unlinked(self.root))

    def test_a_missing_login_is_not_linked(self):
        make_home(self.root, {}, self.root / "nowhere.json")
        self.assertFalse((self.root / ".codex" / "auth.json").is_symlink())

    def test_a_login_codex_replaced_with_a_file_is_kept(self):
        make_home(self.root, {})
        (self.root / ".codex" / "auth.json").write_text("{}", encoding="utf-8")
        self.assertTrue(login_unlinked(self.root))

    def test_the_login_message_tells_which_file_is_newer(self):
        root, own = self.root / "scene root", self.root / "own" / "auth.json"
        left = root / ".codex" / "auth.json"
        for path in (left, own):
            path.parent.mkdir(parents=True)
            path.write_text("{}", encoding="utf-8")
        said = unlinked_message(root, own)
        command = said.split("listed first by: ")[1].splitlines()[0]
        for newer, older in ((left, own), (own, left)):
            os.utime(older, (1_000_000, 1_000_000))
            os.utime(newer, (2_000_000, 2_000_000))
            listed = subprocess.run(["sh", "-c", command], capture_output=True, text=True, check=True).stdout
            self.assertTrue(listed.splitlines()[0].endswith(str(newer)), listed)
        self.assertIn(f"If yours is missing, put {left} in its place.", said)
        self.assertIn(f"If {left} is newer, keep a copy of yours first, then", said)
        self.assertIn("If yours is newer, you signed in again since: leave it as it is.", said)

    def test_agents_work_in_their_workspace_without_asking(self):
        text = codex_config(Path("/tmp/ks-test"))
        self.assertIn('approval_policy = "on-request"', text)
        self.assertIn('sandbox_mode = "workspace-write"', text)
        self.assertIn('approvals_reviewer = "guardian_subagent"', text)
        self.assertIn("use_memories = false", text)
        self.assertLess(text.index("sandbox_mode"), text.index("[features]"))

    def test_trusts_both_spellings_of_the_root(self):
        text = codex_config(Path("/tmp/ks-test"))
        self.assertIn('[projects."/tmp/ks-test/acme-storefront"]', text)


class NeedsCodexLogin(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        self.addCleanup(self.tmp.cleanup)
        make_home(self.root, {})

    def test_a_codex_scene_without_a_login_is_stopped(self):
        plan = {"config": {"stations": {"cook": {"agent": "codex"}}}}
        self.assertTrue(needs_codex_login(plan, self.root))

    def test_a_login_lets_it_run(self):
        (self.root / ".codex" / "auth.json").write_text("{}", encoding="utf-8")
        plan = {"config": {"stations": {"cook": {"agent": "codex"}}}}
        self.assertFalse(needs_codex_login(plan, self.root))

    def test_a_scene_without_agents_needs_none(self):
        self.assertFalse(needs_codex_login({}, self.root))


class Masked(unittest.TestCase):
    def test_hides_an_email_and_keeps_the_rest(self):
        shown = masked("\x1b[1msigned in as pat@corp.test\x1b[0m\r\nready", [])
        self.assertEqual(shown, "signed in as [hidden]\nready")

    def test_hides_private_words_and_costs(self):
        shown = masked("/Users/pat/x cost $3.20", ["/Users/pat", "pat"])
        self.assertEqual(shown, "[hidden]/x cost [hidden]")

    def test_a_clean_screen_is_unchanged(self):
        self.assertEqual(masked("dana@example.com ok", []), "dana@example.com ok")


class Leaks(unittest.TestCase):
    def test_a_demo_screen_is_clean(self):
        self.assertEqual(leaks("\x1b[1mkitchn acme\x1b[0m dana@example.com 13% left", ["/Users/someone"]), [])

    def test_finds_a_private_word_through_escapes(self):
        found = leaks("/Users/some\x1b[0mone/kitchn wait", ["/Users/someone"])
        self.assertEqual(found, ["shows '/Users/someone'", "shows a machine folder: '/Users/'"])

    def test_finds_a_cost(self):
        self.assertEqual(leaks("Est. usage: $0.02", []), ["shows a cost: '$0.02'"])

    def test_finds_an_email_outside_example_com(self):
        self.assertEqual(
            leaks("signed in as owner@mail.test", []),
            ["shows an email address"],
        )

    def test_never_repeats_the_recorders_git_email(self):
        self.assertEqual(leaks("by pat@corp.test", ["pat@corp.test"]), ["shows your git email", "shows an email address"])


class Retime(unittest.TestCase):
    def test_speeds_up_and_caps_gaps(self):
        frames = [[0.0, "a"], [2.0, "b"], [62.0, "c"], [64.0, "d"]]
        played = pacer([at for at, _ in frames], 4, 1.5)
        self.assertEqual(
            retime(frames, played),
            [[0.0, "a"], [0.5, "b"], [2.0, "c"], [2.5, "d"]],
        )

    def test_no_frames(self):
        self.assertEqual(retime([], pacer([], 4, 1.5)), [])

    def test_keeps_the_first_frame_at_zero(self):
        self.assertEqual(retime([[3.0, "a"]], pacer([3.0], 2, 1)), [[0.0, "a"]])

    def test_every_pane_keeps_one_clock(self):
        # The board is idle for a minute while the cook works: on separate
        # clocks the board's next frame would play at 1.5, long before the
        # cook's frame of the same moment.
        cook = [[0.0, "a"], [20.0, "b"], [40.0, "c"], [60.0, "d"]]
        board = [[0.0, "x"], [60.0, "y"]]
        played = pacer([at for kept in (cook, board) for at, _ in kept], 4, 1.5)
        self.assertEqual(retime(cook, played)[-1][0], retime(board, played)[-1][0])
        self.assertEqual(retime(board, played), [[0.0, "x"], [4.5, "y"]])

    def test_a_moment_between_frames_keeps_its_place(self):
        played = pacer([0.0, 10.0], 2, 3)
        self.assertEqual([played(-1), played(4.0), played(10.0), played(30.0)], [0.0, 2.0, 3.0, 6.0])


class Paced(unittest.TestCase):
    PACE = {"speed": 2, "maxGap": 3, "minGap": 0.5}

    def test_panes_and_switches_share_the_clock_and_the_last_frame_ends_it(self):
        frames = {"board": [[0.0, "a"], [4.0, "b"]], "cook": [[0.0, "x"], [6.0, "y"]]}
        self.assertEqual(
            paced(frames, [[5.0, 1]], self.PACE, {"board": 0, "cook": 1}),
            ({"board": [[0.0, "a"], [2.0, "b"]], "cook": [[0.0, "x"], [3.0, "y"]]}, [[2.5, 1]], 3.0),
        )

    def test_a_tab_opens_on_the_screen_its_pane_showed_then(self):
        # "asked" comes 0.2 s after "working", too close to keep by minGap,
        # but it is what the cook shows when its tab comes to the front.
        cook = [[0.0, "start"], [2.0, "working"], [2.4, "asked"], [6.0, "done"]]
        frames, switched, seconds = paced({"cook": cook}, [[3.0, 1]], self.PACE, {"cook": 1})
        shown = trim_hidden(frames["cook"], shown_spans([[0.0, 0], *switched], 1, seconds))
        self.assertEqual(shown, [[0.0, "asked"], [3.0, "done"]])

    def test_a_switch_after_the_last_frame_plays_before_the_loop(self):
        frames = {"board": [[0.0, "a"], [2.0, "b"]], "cook": [[0.0, "x"]]}
        _, switched, seconds = paced(frames, [[6.0, 1]], self.PACE, {"board": 0, "cook": 1})
        self.assertEqual((switched, seconds), ([[3.0, 1]], 6.0))
        self.assertEqual(shown_spans([[0.0, 0], *switched], 1, seconds), [(3.0, 6.0)])

    def test_a_switch_to_another_tab_keeps_no_extra_frame(self):
        board = [[0.0, "a"], [2.0, "b"], [2.4, "c"], [6.0, "d"]]
        frames, _, _ = paced({"board": board}, [[3.0, 1]], self.PACE, {"board": 0})
        self.assertEqual(frames["board"], [[0.0, "a"], [1.0, "b"], [3.0, "d"]])


class SceneEnd(unittest.TestCase):
    def test_a_switch_before_the_end_leaves_the_length(self):
        self.assertEqual(scene_end(18.14, [[3.0, 1], [16.24, 0]], 1.0), 18.14)

    def test_no_switch_leaves_the_length(self):
        self.assertEqual(scene_end(0.0, [], 1.0), 0.0)

    def test_a_switch_at_the_end_or_later_is_held(self):
        self.assertEqual(scene_end(10.0, [[10.0, 1]], 1.0), 11.0)
        self.assertEqual(scene_end(10.0, [[4.0, 0], [12.5, 1]], 1.0), 13.5)


class ClosedRex:
    """A rex whose blocks are all gone."""

    def run(self, *args, check=True):
        if args[0] == "ls":
            return '{"sessions": [{"label": "acme"}]}'
        if args[:2] == ("block", "ls"):
            return '{"blocks": []}'
        raise RexError(f"rex {' '.join(args)}: block not found")


class FlakyRex:
    """A server that has block:1 but fails to capture it, `failures` times."""

    def __init__(self, failures):
        self.failures = failures

    def run(self, *args, check=True):
        if args[0] == "ls":
            return '{"sessions": [{"label": "acme"}]}'
        if args[:2] == ("block", "ls"):
            return '{"blocks": [{"block_id": "block:1"}]}'
        if self.failures:
            self.failures -= 1
            raise RexError("timeout")
        return "a\nb\nc\n"


class Printable(unittest.TestCase):
    def test_a_clean_screen_is_shown(self):
        self.assertEqual(printable("\x1b[1mready\x1b[0m\r\n", ["pat-doe"]), "ready\n")

    def test_what_a_row_shows_is_hidden(self):
        self.assertEqual(printable("by pat-doe\r\nready", ["pat-doe"]), "by [hidden]\nready")

    def test_what_wraps_over_two_rows_hides_the_screen(self):
        self.assertEqual(printable("by pat-\r\ndoe", ["pat-doe"]), "[not shown: it holds something private]")


class Prepare(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name) / "root"
        self.kitchn = Path(self.tmp.name) / "kitchn"
        self.kitchn.write_text("")
        self.root.mkdir()

    def test_a_started_scene_keeps_its_root(self):
        with (
            mock.patch("record.start_server", return_value="proc"),
            mock.patch.dict(os.environ, {"CODEX_HOME": self.tmp.name}),
        ):
            self.assertEqual(prepare(self.root, str(self.kitchn), {}, "brigade", "unix:///x"), "proc")
        self.assertTrue((self.root / "bin" / "kitchn").exists())


class StopsHeld(unittest.TestCase):
    def setUp(self):
        def stopped(*_):
            raise SystemExit("stopped")

        self.addCleanup(signal.signal, signal.SIGTERM, signal.signal(signal.SIGTERM, stopped))
        self.handler = stopped

    def test_a_stop_acts_once_the_block_is_done(self):
        done = []
        with self.assertRaises(SystemExit):
            with stops_held():
                signal.raise_signal(signal.SIGTERM)
                done.append("cleaned")
        self.assertEqual(done, ["cleaned"])
        self.assertIs(signal.getsignal(signal.SIGTERM), self.handler)

    def test_no_stop_changes_nothing(self):
        with stops_held():
            pass
        self.assertIs(signal.getsignal(signal.SIGTERM), self.handler)

    def test_an_error_in_the_block_is_kept(self):
        with self.assertRaises(RexError):
            with stops_held():
                raise RexError("gone")
        self.assertIs(signal.getsignal(signal.SIGTERM), self.handler)


class WriteScene(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.path = Path(tmp.name) / "acme.json"
        self.path.write_text("old", encoding="utf-8")

    def assert_only(self, text):
        self.assertEqual(self.path.read_text(encoding="utf-8"), text)
        self.assertEqual(list(self.path.parent.iterdir()), [self.path])

    def cut_short(self, error):
        def write(path, text, encoding):
            with open(path, "w", encoding=encoding) as f:
                f.write(text[:2])
            raise error

        with mock.patch.object(Path, "write_text", write), self.assertRaises(type(error)):
            write_scene(self.path, "new scene")

    def test_replaces_the_scene(self):
        write_scene(self.path, "new scene")
        self.assert_only("new scene")

    def test_a_stop_half_way_keeps_the_old_scene(self):
        self.cut_short(SystemExit("stopped"))
        self.assert_only("old")

    def test_a_full_disk_keeps_the_old_scene(self):
        self.cut_short(OSError("no space left on device"))
        self.assert_only("old")


# Runs record.py's main with its folders in the test's own.
RUN = """
import os, sys
from pathlib import Path
import record
at = Path(os.environ["TEST_FOLDER"])
record.HERE, record.OUT, record.ROOT, record.SETTLE = at / "scenes", at / "out", at / "root", 0
record.START = 120  # a busy machine starts the fake server late
sys.argv = ["record.py", str(at / "bin" / "kitchn"), "acme"]
record.main()
"""


class Recording(unittest.TestCase):
    """The whole recorder, in a process of its own, on a fake rex."""

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.at = Path(tmp.name)
        self.root = self.at / "root"
        self.login = self.at / "codex" / "auth.json"
        for folder in ("bin", "scenes", "out", "codex", "recorder-home"):
            (self.at / folder).mkdir()
        self.login.write_text("{}", encoding="utf-8")
        self.program("rex", f"#!{sys.executable}\n" + (HERE / "fake_rex.py").read_text(encoding="utf-8"))
        self.program("kitchn", "#!/bin/sh\n")
        (self.at / "scenes" / "demo-repo.sh").write_text('mkdir "$1"\n', encoding="utf-8")
        spec = scene()
        spec["record"]["seconds"] = 0.3
        spec["record"]["panes"]["board"]["steps"] = []
        (self.at / "scenes" / "acme.json").write_text(json.dumps(spec), encoding="utf-8")
        self.scene_file = self.at / "out" / "acme.json"
        self.scene_file.write_text("the last recording", encoding="utf-8")
        self.addCleanup(self.stop_server)

    def program(self, name, text):
        path = self.at / "bin" / name
        path.write_text(text, encoding="utf-8")
        path.chmod(0o755)

    def server_lives(self):
        with open(self.at / "bin" / "server.lock", encoding="utf-8") as lock:
            try:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                return True
        return False

    def stop_server(self):
        if (self.at / "bin" / "server.lock").exists() and self.server_lives():
            os.kill(int((self.at / "bin" / "server.pid").read_text(encoding="utf-8")), signal.SIGKILL)

    def record(self, **does):
        (self.at / "bin" / "does.json").write_text(json.dumps(does), encoding="utf-8")
        env = {
            "PATH": f"{self.at / 'bin'}:/usr/bin:/bin",
            "HOME": str(self.at / "recorder-home"),
            "CODEX_HOME": str(self.login.parent),
            "GIT_CONFIG_GLOBAL": os.devnull,
            "PYTHONDONTWRITEBYTECODE": "1",
            "TEST_FOLDER": str(self.at),
        }
        return subprocess.run(
            [sys.executable, "-c", RUN], cwd=HERE, env=env, capture_output=True, text=True, timeout=240, check=False
        )

    def assert_nothing_left(self):
        self.assertEqual(self.scene_file.read_text(encoding="utf-8"), "the last recording")
        self.assertFalse(self.server_lives())

    def test_a_recording_writes_its_scene_and_cleans_up(self):
        done = self.record(screen="ready")
        self.assertEqual((done.returncode, done.stderr), (0, ""))
        written = json.loads(self.scene_file.read_text(encoding="utf-8"))
        self.assertEqual(written["panes"]["board"]["frames"], [[0.0, "ready"]])
        self.assertFalse(self.server_lives())
        self.assertFalse(self.root.exists())

    def test_a_pane_without_a_screen_writes_nothing(self):
        done = self.record(screen="")
        self.assertEqual(done.returncode, 1)
        self.assertIn("acme: no screen of pane board", done.stderr)
        self.assert_nothing_left()
        self.assertFalse(self.root.exists())

    def assert_stopped(self, done):
        self.assertEqual((done.returncode, done.stderr), (1, "stopped: an unfinished recording writes nothing\n"))
        self.assert_nothing_left()
        self.assertFalse(self.root.exists())

    def test_a_stop_while_the_server_starts_leaves_no_server(self):
        self.assert_stopped(self.record(listens=False, on={"server run": "stop"}))

    def test_a_stop_while_recording_leaves_no_server(self):
        self.assert_stopped(self.record(screen="ready", on={"capture": "stop"}))

    def test_a_stop_while_cleaning_up_leaves_no_server(self):
        self.assert_stopped(self.record(screen="ready", on={"kill": "stop"}))

    def test_a_failed_start_leaves_no_root(self):
        (self.at / "scenes" / "demo-repo.sh").write_text("exit 3\n", encoding="utf-8")
        self.assertNotEqual(self.record().returncode, 0)
        self.assert_nothing_left()
        self.assertFalse(self.root.exists())

    def test_a_server_that_ends_at_once_leaves_no_root(self):
        done = self.record(on={"server run": "exit"})
        self.assertIn("the scratch Rex server did not start", done.stderr)
        self.assert_nothing_left()
        self.assertFalse(self.root.exists())

    def test_a_recording_that_fails_while_it_cleans_up_writes_nothing(self):
        done = self.record(screen="ready", on={"new": "replace login"})
        self.assertEqual(done.returncode, 1)
        self.assertIn("Codex replaced the login link", done.stderr)
        self.assertIn(f"your own {self.login} may be", done.stderr)
        self.assert_nothing_left()
        self.assertTrue((self.root / ".codex" / "auth.json").is_file())


class ScreenUnlessClosed(unittest.TestCase):
    def test_reads_a_live_pane(self):
        class Live:
            def run(self, *args, check=True):
                return "a\r\nb\r\nc\n"

        self.assertEqual(screen_unless_closed(Live(), "block:1", {"rows": 2, "attach": {}}), "b\r\nc")

    def test_an_attached_pane_that_closed_is_none(self):
        how = {"rows": 2, "attach": {"window": "cook:"}}
        self.assertIsNone(screen_unless_closed(ClosedRex(), "block:1", how))

    def test_a_pane_that_is_still_there_is_read_again(self):
        rex = FlakyRex(failures=1)
        self.assertEqual(screen_unless_closed(rex, "block:1", {"rows": 2, "attach": {}}), "b\r\nc")

    def test_a_pane_that_is_there_but_cannot_be_read_stops_the_recording(self):
        with self.assertRaises(RexError):
            screen_unless_closed(FlakyRex(failures=2), "block:1", {"rows": 2, "attach": {}})

    def test_a_pane_the_recorder_opened_still_fails(self):
        with self.assertRaises(RexError):
            screen_unless_closed(ClosedRex(), "block:1", {"rows": 2, "command": ["bash"]})


class FromZero(unittest.TestCase):
    def test_the_first_screen_shows_from_the_start(self):
        self.assertEqual(from_zero([[2.5, "a"], [3.0, "b"]]), [[0.0, "a"], [3.0, "b"]])

    def test_no_frames(self):
        self.assertEqual(from_zero([]), [])


class Tabs(unittest.TestCase):
    def tabbed(self):
        spec = scene(
            tabs=["kitchen", "cook"],
            layout={"tabs": [{"row": [{"pane": "board"}]}, {"row": [{"pane": "cook"}]}]},
        )
        spec["record"]["panes"]["cook"] = {"cols": 80, "rows": 24, "command": ["bash"]}
        spec["record"]["switches"] = [{"when": "asked", "pane": "cook", "tab": 1}, {"after": 5, "tab": 0}]
        return spec

    def test_a_scene_by_tabs_is_sound(self):
        self.assertEqual(problems(self.tabbed()), [])

    def test_refuses_a_row_short_of_a_tab(self):
        spec = self.tabbed()
        spec["tabs"].append("another cook")
        self.assertIn("layout.tabs needs one row for each of the scene's tabs", problems(spec))

    def test_refuses_tabs_of_different_sizes(self):
        spec = self.tabbed()
        spec["record"]["panes"]["cook"]["cols"] = 90
        self.assertIn(
            "each tab's panes add up to the same columns and rows, so the window keeps its size",
            problems(spec),
        )

    def test_refuses_a_pane_in_two_tabs(self):
        spec = self.tabbed()
        spec["layout"]["tabs"][1]["row"].append({"pane": "board"})
        self.assertIn("pane board is laid out more than once", problems(spec))

    def test_refuses_switches_without_tabs(self):
        spec = scene()
        spec["record"]["switches"] = [{"after": 1, "tab": 0}]
        self.assertIn("switches need a layout by tabs", problems(spec))

    def test_refuses_a_switch_to_a_missing_tab_or_pane(self):
        spec = self.tabbed()
        spec["record"]["switches"] = [{"after": 1, "tab": 2}, {"when": "x", "pane": "shell", "tab": 0}, {"tab": 1}]
        self.assertEqual(
            problems(spec),
            [
                "a switch to tab 2, which the layout has not",
                "a switch that waits for text names the text and a recorded pane",
                "a switch waits for text, a number of seconds, or both",
            ],
        )

    def test_shown_spans_follow_the_switches(self):
        switches = [[0.0, 0], [4.0, 1], [9.0, 0], [9.0, 1]]
        self.assertEqual(shown_spans(switches, 0, 12.0), [(0.0, 4.0)])
        self.assertEqual(shown_spans(switches, 1, 12.0), [(4.0, 9.0), (9.0, 12.0)])
        self.assertEqual(shown_spans(switches, 2, 12.0), [])

    def test_trim_keeps_what_is_seen_the_opening_screen_and_the_poster(self):
        frames = [[0.0, "a"], [1.0, "b"], [2.0, "c"], [5.0, "d"], [7.0, "e"], [8.0, "f"], [9.0, "g"]]
        kept = trim_hidden(frames, [(2.5, 6.0)])
        self.assertEqual(kept, [[0.0, "c"], [5.0, "d"], [9.0, "g"]])

    def test_trim_of_a_tab_never_shown_keeps_only_the_poster(self):
        self.assertEqual(trim_hidden([[0.0, "a"], [1.0, "b"]], []), [[0.0, "b"]])
        self.assertEqual(trim_hidden([], [(0.0, 1.0)]), [])


class Thin(unittest.TestCase):
    def test_drops_frames_too_close_together(self):
        frames = [[0.0, "a"], [0.2, "b"], [0.5, "c"], [0.6, "d"], [1.2, "e"]]
        self.assertEqual(thin(frames, 0.5, []), [[0.0, "a"], [0.5, "c"], [1.2, "e"]])

    def test_keeps_the_final_frame(self):
        frames = [[0.0, "a"], [0.6, "b"], [0.7, "c"]]
        self.assertEqual(thin(frames, 0.5, []), [[0.0, "a"], [0.7, "c"]])
        self.assertEqual(thin([[0.0, "a"], [0.1, "b"]], 0.5, []), [[0.0, "a"], [0.1, "b"]])

    def test_the_final_frame_never_replaces_the_one_a_tab_opens_on(self):
        frames = [[0.0, "a"], [0.6, "b"], [0.8, "c"]]
        self.assertEqual(thin(frames, 0.5, [0.7]), frames)

    def test_zero_keeps_everything(self):
        frames = [[0.0, "a"], [0.1, "b"]]
        self.assertEqual(thin(frames, 0, []), frames)
        self.assertEqual(thin([], 0.5, [1.0]), [])


class Tokens(unittest.TestCase):
    def test_finds_a_token_count(self):
        self.assertEqual(leaks("Working (39s · ↓ 5.7k tokens)", []), ["shows a token count: '5.7k tokens'"])

    def test_the_word_alone_is_fine(self):
        self.assertEqual(leaks("tokens are refreshed by the login", []), [])


class Drivers(unittest.TestCase):
    def test_keeps_the_error_that_stopped_it(self):
        def fail() -> None:
            raise RexError("rex block call: no such block")

        d = Driver(fail)
        d.start()
        d.join()
        self.assertIsInstance(d.error, RexError)

    def test_a_clean_run_has_no_error(self):
        done = []
        d = Driver(done.append, "typed")
        d.start()
        d.join()
        self.assertIsNone(d.error)
        self.assertEqual(done, ["typed"])

    def test_keeps_a_system_exit_too(self):
        def leave() -> None:
            raise SystemExit("gone")

        d = Driver(leave)
        d.start()
        d.join()
        self.assertIsInstance(d.error, SystemExit)


if __name__ == "__main__":
    unittest.main()


class HomePathsTest(unittest.TestCase):
    def test_the_root_reads_as_home(self):
        root = Path("/tmp/ks-test")
        shown = home_paths("cwd /tmp/ks-test/acme-storefront and /private/tmp/ks-test/kr-home", root)
        self.assertEqual(shown, "cwd ~/acme-storefront and ~/kr-home" + " " * (11 + 19))

    def test_a_root_cut_by_an_ellipsis_reads_as_home(self):
        shown = home_paths("cat ~/kr-home/working.md /tmp/ks…  0s", Path("/tmp/ks-test"))
        self.assertEqual(shown, "cat ~/kr-home/working.md ~…  0s" + " " * 6)

    def test_an_ellipsis_past_the_root_keeps_the_rest(self):
        shown = home_paths("/tmp/ks-test/acme-sto…", Path("/tmp/ks-test"))
        self.assertEqual(shown, "~/acme-sto…" + " " * 11)

    def test_another_folder_cut_short_is_left_to_the_guard(self):
        shown = home_paths("/var/folders/x…", Path("/tmp/ks-test"))
        self.assertEqual(shown, "/var/folders/x…")

    def test_a_coloured_band_keeps_its_width_and_style_to_the_end(self):
        band = "\x1b[48;5;8m"
        rows = f"{band}cat /tmp/ks-test/a   \x1b[0m\r\n{band}next                 \x1b[0m\r\nend"
        shown = home_paths(rows, Path("/tmp/ks-test")).split("\r\n")
        self.assertEqual(shown[0], f"{band}cat ~/a   " + " " * 11 + "\x1b[0m")
        self.assertEqual(shown[1:], rows.split("\r\n")[1:])

    def test_a_screen_without_the_root_is_unchanged(self):
        self.assertEqual(home_paths("kitchn · acme", Path("/tmp/ks-test")), "kitchn · acme")

    def test_another_folder_is_left_for_the_guard(self):
        shown = home_paths("/tmp/other/x", Path("/tmp/ks-test"))
        self.assertEqual(leaks(shown, []), ["shows a machine folder: '/tmp/'"])


class MachinePathTest(unittest.TestCase):
    def test_a_temp_folder_is_refused(self):
        found = leaks("in /var/folders/jk/abc/T/x", [])
        self.assertEqual(found, ["shows a machine folder: '/var/folders'"])

    def test_a_path_wrapped_across_rows_is_refused(self):
        found = leaks("run /pri\r\nvate/tmp/ks-cook/bin/kitchn", [])
        self.assertIn("shows a machine folder: '/private'", found)

    def test_a_home_path_reads_clean(self):
        self.assertEqual(leaks("~/kr-home/worktrees/acme-storefront", []), [])


class TrustPromptTest(unittest.TestCase):
    def test_a_trust_prompt_is_refused(self):
        spec = json.loads((HERE / "cook.json").read_text(encoding="utf-8"))
        spec["record"]["prompts"] = [{"text": "Trust this folder?", "keys": "\r"}]
        self.assertTrue(any("trust prompt" in p for p in problems(spec)))

