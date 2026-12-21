"""Tests for record.py's pure parts; recording itself needs rex and kitchn."""

import json
import unittest

from pathlib import Path

from record import HERE, Driver, RexError, home_paths, keep, last_rows, leaks, problems, retime, thin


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
            ["shows an email address: 'owner@mail.test'"],
        )


class Retime(unittest.TestCase):
    def test_speeds_up_and_caps_gaps(self):
        frames = [[0.0, "a"], [2.0, "b"], [62.0, "c"], [64.0, "d"]]
        self.assertEqual(
            retime(frames, 4, 1.5),
            [[0.0, "a"], [0.5, "b"], [2.0, "c"], [2.5, "d"]],
        )

    def test_no_frames(self):
        self.assertEqual(retime([], 4, 1.5), [])

    def test_keeps_the_first_frame_at_zero(self):
        self.assertEqual(retime([[3.0, "a"]], 2, 1), [[0.0, "a"]])


class Thin(unittest.TestCase):
    def test_drops_frames_too_close_together(self):
        frames = [[0.0, "a"], [0.2, "b"], [0.5, "c"], [0.6, "d"], [1.2, "e"]]
        self.assertEqual(thin(frames, 0.5), [[0.0, "a"], [0.5, "c"], [1.2, "e"]])

    def test_keeps_the_final_frame(self):
        frames = [[0.0, "a"], [0.6, "b"], [0.7, "c"]]
        self.assertEqual(thin(frames, 0.5), [[0.0, "a"], [0.7, "c"]])
        self.assertEqual(thin([[0.0, "a"], [0.1, "b"]], 0.5), [[0.0, "a"], [0.1, "b"]])

    def test_zero_keeps_everything(self):
        frames = [[0.0, "a"], [0.1, "b"]]
        self.assertEqual(thin(frames, 0), frames)
        self.assertEqual(thin([], 0.5), [])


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
        self.assertEqual(shown, "cwd ~/acme-storefront and ~/kr-home")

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

