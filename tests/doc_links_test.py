"""Runs scripts/doc_links.py on scratch repositories.

Usage: python3 tests/doc_links_test.py
"""

import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parent.parent / "scripts" / "doc_links.py"


class DocLinks(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name)
        self.git("init", "-q")
        self.write("old.md", "[gone](gone.md)\n")
        self.write("docs/guide.md", "# Guide\n\n## Run `just`, twice!\n\n## Same\n\n## Same\n")
        self.git("add", ".")
        self.git("commit", "-q", "-m", "start")

    def git(self, *args):
        settings = ["user.name=t", "user.email=t@t", "commit.gpgsign=false"]
        flags = [f for s in settings for f in ("-c", s)]
        env = {
            **os.environ,
            "GIT_CONFIG_GLOBAL": os.devnull,
            "GIT_CONFIG_NOSYSTEM": "1",
        }
        subprocess.run(["git", "-C", self.root, *flags, *args], check=True, env=env)

    def write(self, name, text):
        path = self.root / name
        path.parent.mkdir(exist_ok=True)
        path.write_text(text, encoding="utf-8")

    def check(self, text, base="HEAD"):
        self.write("README.md", text)
        run = [sys.executable, SCRIPT, "--root", self.root, base]
        return subprocess.run(run, capture_output=True, text=True, check=False)

    def test_links_that_resolve_pass(self):
        out = self.check(
            "# Shop\n[a](docs/guide.md) [b](docs/) [c](#shop) [d]\n"
            "[e](docs/guide.md#run-just-twice) [f](./docs/guide.md#same-1 \"Title\")\n"
            "[web](https://acme.test/x) [mail](mailto:a@acme.test) [site](/docs/x/)\n"
            "`[code](no.md)`\n\n```\n[code](no.md)\n```\n\n[d]: <docs/guide.md>\n"
        )
        self.assertEqual(out.returncode, 0, out.stderr)
        self.assertIn("1 changed document(s)", out.stdout)

    def test_a_target_may_hold_parentheses_in_pairs(self):
        self.write("docs/shop_(old).md", "# Old\n")
        self.write("docs/a((b)c).md", "# Nested\n")
        out = self.check(
            "([a](docs/shop_(old).md)) [b](docs/shop_(old).md#old \"T\") [c](docs/a((b)c).md)\n"
        )
        self.assertEqual(out.returncode, 0, out.stderr)
        out = self.check("([a](docs/shop_(new).md))\n")
        self.assertEqual(
            out.stderr.strip(),
            "README.md: docs/shop_(new).md: no such file in the repository",
        )

    def test_each_broken_link_is_named(self):
        out = self.check(
            "[a](no.md) [b](docs/guide.md#same-2) [c](#none) [d](../out.md) [e]\n\n[e]: Docs/guide.md\n"
        )
        self.assertEqual(out.returncode, 1)
        self.assertEqual(
            out.stderr.splitlines(),
            [
                "README.md: no.md: no such file in the repository",
                "README.md: docs/guide.md#same-2: no such heading in docs/guide.md",
                "README.md: #none: no such heading in README.md",
                "README.md: ../out.md: no such file in the repository",
                "README.md: Docs/guide.md: no such file in the repository",
            ],
        )

    def test_only_changed_documents_are_read(self):
        out = self.check("# Shop\n")
        self.assertEqual(out.returncode, 0, out.stderr)
        self.write("old.md", "[gone](gone.md) still\n")
        self.assertEqual(self.check("# Shop\n").returncode, 1)
        (self.root / "old.md").unlink()
        self.assertEqual(self.check("# Shop\n").returncode, 0, "a removed document")

    def test_a_base_git_does_not_know_is_an_error(self):
        out = self.check("# Shop\n", base="nowhere")
        self.assertEqual(out.returncode, 1)
        self.assertIn("doc_links: ", out.stderr)


if __name__ == "__main__":
    unittest.main()
