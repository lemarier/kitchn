"""Joins the change notes in changes/ into CHANGES.md at release.

Each branch adds its notes as changes/<branch>.md (see changes/README.md).
This puts them, in file name order, at the top of the version's section in
CHANGES.md, adding that section when it is new, then deletes them. Nothing is
written unless every note and CHANGES.md read well.

Usage: python3 scripts/changelog.py [--check] [--root DIR] [VERSION]

VERSION defaults to the workspace version in Cargo.toml. --check only reads
the notes, and changes nothing.
"""

import argparse
import os
import re
import sys
from pathlib import Path

VERSION = re.compile(r"(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)")


class ChangelogError(Exception):
    """Why the notes cannot be joined."""


def parse_version(text):
    match = VERSION.fullmatch(text)
    if match is None:
        raise ChangelogError(f"{text!r} is not a version (major.minor.patch)")
    return tuple(int(part) for part in match.groups())


def workspace_version(root):
    """`version` under `[workspace.package]` (tomllib needs Python 3.11)."""
    table = None
    for line in (root / "Cargo.toml").read_text(encoding="utf-8").splitlines():
        if line.startswith("["):
            table = line.strip()
        elif table == "[workspace.package]":
            match = re.fullmatch(r'version\s*=\s*"([^"]*)"\s*', line)
            if match:
                return match.group(1)
    raise ChangelogError("Cargo.toml has no version under [workspace.package]")


def fragments(root):
    """The note files, in file name order."""
    found = []
    for path in sorted((root / "changes").iterdir(), key=lambda p: p.name):
        if path.name == "README.md" or path.name.startswith("."):
            continue
        if path.suffix != ".md" or path.is_symlink() or not path.is_file():
            raise ChangelogError(
                f"changes/{path.name}: only <branch>.md files go in changes/"
            )
        found.append(path)
    return found


def read_items(path):
    """A note file's list items, checked, without blank lines."""
    lines = []
    for number, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
        line = line.rstrip()
        if not line:
            continue
        item = line.startswith("- ")
        if not item and not (lines and line.startswith("  ")):
            raise ChangelogError(
                f"changes/{path.name}:{number}: expected a '- ' item or its "
                "continuation, indented by two spaces"
            )
        lines.append(line)
    if not lines:
        raise ChangelogError(f"changes/{path.name}: is empty")
    return "\n".join(lines)


def check_versions(changes):
    """Refuses headings kitchn would not read: each a version, newest first."""
    last = None
    for heading in re.findall(r"^## (.*)", changes, re.MULTILINE):
        try:
            version = parse_version(heading.strip())
        except ChangelogError as error:
            raise ChangelogError(f'CHANGES.md heading "## {heading}": {error}') from None
        if last is not None and last <= version:
            raise ChangelogError(
                f'CHANGES.md heading "## {heading}": versions go newest first, each once'
            )
        last = version


def join(changes, version, items):
    """CHANGES.md's text with `items` at the top of `version`'s section."""
    wanted = parse_version(version)
    check_versions(changes)
    newest = re.search(r"^## (.*)\n*", changes, re.MULTILINE)
    if newest is None:
        return f"{changes.rstrip()}\n\n## {version}\n\n{items}\n"
    current = parse_version(newest.group(1).strip())
    if wanted < current:
        raise ChangelogError(
            f"CHANGES.md is already at {newest.group(1).strip()}, after {version}"
        )
    if wanted == current:
        head, rest = changes[: newest.start()], changes[newest.end() :]
        return f"{head}## {version}\n\n{items}\n{rest}"
    head, rest = changes[: newest.start()], changes[newest.start() :]
    return f"{head}## {version}\n\n{items}\n\n{rest}"


def run(root, version, check):
    """Joins or checks the notes; returns the line to print."""
    paths = fragments(root)
    items = [read_items(path) for path in paths]
    if check:
        return f"changes/: {len(paths)} note file(s), all well formed"
    if not paths:
        raise ChangelogError("changes/ holds no notes to join")
    version = version or workspace_version(root)
    target = root / "CHANGES.md"
    text = join(target.read_text(encoding="utf-8"), version, "\n".join(items))
    # The notes go only once CHANGES.md holds them, whole.
    partial = root / "CHANGES.md.tmp"
    partial.write_text(text, encoding="utf-8")
    os.replace(partial, target)
    for path in paths:
        path.unlink()
    return f"CHANGES.md: joined {len(paths)} note file(s) into {version}"


def main():
    parser = argparse.ArgumentParser(
        description="Join changes/*.md into CHANGES.md and delete them."
    )
    parser.add_argument("version", nargs="?", help="default: the workspace version")
    parser.add_argument("--check", action="store_true", help="only read the notes")
    parser.add_argument(
        "--root", type=Path, default=Path(__file__).resolve().parent.parent
    )
    args = parser.parse_args()
    try:
        print(run(args.root, args.version, args.check))
    except (ChangelogError, OSError, UnicodeDecodeError) as error:
        print(f"changelog: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
