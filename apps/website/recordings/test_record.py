"""Tests for record.py: what a capture keeps, and when a cast is refused.

Run: python3 -m unittest discover -s apps/website/recordings
"""

from __future__ import annotations

import os
import threading
import time
import unittest

import record

HIDDEN = b"\x1b[39m\x1b[49m\x1b[59m\x1b[0m\x1b[?25l"
SHOWN = b"\x1b[39m\x1b[49m\x1b[59m\x1b[0m\x1b[?25h\x1b[21;56H"
FRAME = b"\x1b[1;1H\x1b[1m kitchn \x1b[22m\x1b[3;5Hacme" + HIDDEN
NEXT_FRAME = b"\x1b[4;2Hnot yet" + HIDDEN

SCENE = record.Scene(
    name="answer",
    title="t",
    cols=40,
    rows=10,
    opening_hold=1.0,
    steps=(),
    expect="would answer Q3",
)


def read_writes(*writes: bytes) -> bytes:
    """What read_until_quiet keeps when the board's output arrives in
    these separate writes, a little apart."""
    r, w = os.pipe()

    def writer() -> None:
        for data in writes:
            os.write(w, data)
            time.sleep(0.05)

    t = threading.Thread(target=writer)
    t.start()
    try:
        return record.read_until_quiet(r)
    finally:
        t.join()
        os.close(w)
        os.close(r)


class FoldTicks(unittest.TestCase):
    def test_a_capture_does_not_depend_on_how_reads_split_it(self) -> None:
        together = read_writes(FRAME + HIDDEN + HIDDEN)
        apart = read_writes(FRAME, HIDDEN, HIDDEN)
        split_tick = read_writes(FRAME + HIDDEN[:9], HIDDEN[9:] + HIDDEN)
        self.assertEqual(together, FRAME)
        self.assertEqual(apart, FRAME)
        self.assertEqual(split_tick, FRAME)

    def test_a_run_of_ticks_keeps_the_last_cursor(self) -> None:
        self.assertEqual(record.fold_ticks(FRAME + SHOWN + SHOWN), FRAME[: -len(HIDDEN)] + SHOWN)

    def test_leading_ticks_go_and_the_next_frame_keeps_its_cursor_move(self) -> None:
        self.assertEqual(record.fold_ticks(HIDDEN + SHOWN + NEXT_FRAME), NEXT_FRAME)

    def test_output_without_ticks_is_kept_as_is(self) -> None:
        self.assertEqual(record.fold_ticks(b"\x1b[2;2Hplain"), b"\x1b[2;2Hplain")
        self.assertEqual(record.fold_ticks(b""), b"")


class Problem(unittest.TestCase):
    def events(self, last: str) -> list[tuple[float, str]]:
        return [(0.0, "\x1b[1;1Hboard"), (2.0, last), (5.0, "")]

    def test_a_clean_run_showing_the_expected_text_passes(self) -> None:
        events = self.events("\x1b[30;2Hdemo: would\x1b[30;14Hanswer\x1b[30;21HQ3 with")
        self.assertIsNone(record.problem(SCENE, events, 0, 5.0))

    def test_a_board_that_failed_is_refused(self) -> None:
        events = self.events("demo: would answer Q3")
        reason = record.problem(SCENE, events, 1 << 8, 5.0)
        self.assertIsNotNone(reason)
        self.assertIn("exited", str(reason))

    def test_a_run_that_drew_nothing_is_refused(self) -> None:
        self.assertEqual(record.problem(SCENE, [(5.0, "")], 0, 5.0), "the board drew nothing")

    def test_a_last_frame_without_the_expected_text_is_refused(self) -> None:
        reason = record.problem(SCENE, self.events("\x1b[2;2Hsomething else"), 0, 5.0)
        self.assertIn("would answer Q3", str(reason))

    def test_a_scene_over_its_budget_is_refused(self) -> None:
        events = self.events("demo: would answer Q3")
        self.assertIn("over", str(record.problem(SCENE, events, 0, record.MAX_SCENE_SECS + 1)))


if __name__ == "__main__":
    unittest.main()
