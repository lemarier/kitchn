"""Runs scripts/changelog.py on scratch repositories.

Usage: python3 tests/changelog_test.py
"""

import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parent.parent / "scripts" / "changelog.py"
RELEASED = "# What's new\n\nIntro.\n\n## 0.2.0\n\n- Old one.\n- Old two.\n\n## 0.1.0\n\n- First.\n"
CARGO = '[workspace]\nmembers = []\n\n[workspace.package]\nversion = "0.3.0"\n\n[workspace.dependencies]\nversion = "9.9.9"\n'


class Changelog(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name)
        (self.root / "changes").mkdir()
        self.write("changes/README.md", "# The format\n")
        self.write("CHANGES.md", RELEASED)
        self.write("Cargo.toml", CARGO)

    def write(self, name, text):
        (self.root / name).write_text(text, encoding="utf-8")

    def changes(self):
        return (self.root / "CHANGES.md").read_text(encoding="utf-8")

    def files(self):
        return sorted(p.name for p in (self.root / "changes").iterdir())

    def run_script(self, *args):
        return subprocess.run(
            [sys.executable, str(SCRIPT), "--root", str(self.root), *args],
            capture_output=True,
            text=True,
            timeout=60,
        )

    def refused(self, reason, *args):
        """The run fails for `reason` and leaves every file as it was."""
        before = self.changes(), self.files()
        result = self.run_script(*args)
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn(reason, result.stderr)
        self.assertEqual((self.changes(), self.files()), before)

    def test_a_new_version_gets_its_section_in_file_name_order(self):
        self.write("changes/zebra.md", "- Zebra.\n")
        self.write("changes/apple.md", "\n- Apple, on\n  two lines.\n\n- Apple again.")
        result = self.run_script()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(
            self.changes(),
            "# What's new\n\nIntro.\n\n## 0.3.0\n\n- Apple, on\n  two lines.\n"
            "- Apple again.\n- Zebra.\n\n## 0.2.0\n\n- Old one.\n- Old two.\n\n"
            "## 0.1.0\n\n- First.\n",
        )
        self.assertEqual(self.files(), ["README.md"])

    def test_the_newest_version_keeps_its_one_section(self):
        self.write("changes/late.md", "- Late.\n")
        result = self.run_script("0.2.0")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(
            self.changes(), RELEASED.replace("- Old one.", "- Late.\n- Old one.")
        )

    def test_the_first_version_goes_under_the_introduction(self):
        self.write("CHANGES.md", "# What's new\n\nIntro.\n")
        self.write("changes/one.md", "- One.\n")
        result = self.run_script("0.1.0")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(
            self.changes(), "# What's new\n\nIntro.\n\n## 0.1.0\n\n- One.\n"
        )

    def test_versions_compare_as_numbers(self):
        self.write("changes/one.md", "- One.\n")
        self.write("CHANGES.md", "# New\n\n## 0.10.0\n\n- Ten.\n")
        self.refused("already at 0.10.0", "0.9.0")

    def test_a_bad_version_is_refused(self):
        self.write("changes/one.md", "- One.\n")
        for version in ("v0.3.0", "0.3", "0.3.0-rc1"):
            self.refused("is not a version", version)

    def test_nothing_to_join_is_refused(self):
        self.refused("holds no notes")

    def test_one_malformed_note_stops_the_whole_join(self):
        self.write("changes/good.md", "- Good.\n")
        for text, reason in (
            ("", "is empty"),
            ("## Added\n\n- One.\n", "malformed.md:1:"),
            ("  Continues nothing.\n", "malformed.md:1:"),
            ("- One\nnot indented.\n", "malformed.md:2:"),
        ):
            with self.subTest(text=text):
                self.write("changes/malformed.md", text)
                self.refused(reason)
                self.refused(reason, "--check")

    def test_any_unreadable_heading_stops_the_join(self):
        self.write("changes/one.md", "- One.\n")
        for heading, reason in (
            ("broken", "is not a version"),
            ("0.2.0", "newest first, each once"),
            ("0.2.1", "newest first, each once"),
        ):
            with self.subTest(heading=heading):
                self.write("CHANGES.md", RELEASED.replace("## 0.1.0", f"## {heading}"))
                self.refused(f'CHANGES.md heading "## {heading}": ')
                self.refused(reason)

    def test_a_stray_file_or_folder_is_refused(self):
        (self.root / "changes" / "david").mkdir()
        self.refused("changes/david", "--check")

    def test_check_changes_nothing(self):
        self.write("changes/one.md", "- One.\n")
        result = self.run_script("--check")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.changes(), RELEASED)
        self.assertEqual(self.files(), ["README.md", "one.md"])


if __name__ == "__main__":
    unittest.main()
