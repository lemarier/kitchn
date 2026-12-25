"""Checks the relative links of changed Markdown, without the network.

Each link in a *.md or *.mdx file changed since BASE must lead to a file or
folder of the repository, and its #anchor to a heading (or an id) there. Web
addresses and links from a site's root (/docs/...) are not checked.

Usage: python3 scripts/doc_links.py [--root DIR] BASE
"""

import argparse
import posixpath
import re
import subprocess
import sys
from pathlib import Path
from urllib.parse import unquote

FENCE = re.compile(r"^ {0,3}(`{3,}|~{3,}).*?(?:^ {0,3}\1[`~]*[ \t]*$|\Z)", re.M | re.S)
CODE = re.compile(r"(?<!`)(`+)(?!`).+?(?<!`)\1(?!`)", re.S)
# A target may hold parentheses, in pairs: docs/shop_(old).md.
TARGET = r"(?:[^\s()]|\((?:[^\s()]|\([^\s()]*\))*\))+"
INLINE = re.compile(rf"\]\(\s*(?:<([^>\n]*)>|({TARGET}))(?:\s+[\"'(][^)]*)?\s*\)")
REFERENCE = re.compile(r"^ {0,3}\[[^\]\n]+\]:\s*<?([^\s>]+)", re.M)
HEADING = re.compile(r"^ {0,3}#{1,6}[ \t]+(.+?)[ \t]*#*[ \t]*$", re.M)
ID = re.compile(r"<[^>]*\b(?:id|name)=[\"']([^\"']+)[\"']")
ELSEWHERE = re.compile(r"[a-zA-Z][a-zA-Z0-9+.-]*:|/")


def git(root, *args):
    out = subprocess.run(["git", "-C", root, *args], check=True, capture_output=True)
    return [p for p in out.stdout.decode("utf-8").split("\0") if p]


def is_document(path):
    return path.lower().endswith((".md", ".mdx"))


def anchors(text):
    """The anchors of a page, as GitHub names them."""
    text = FENCE.sub("", text)
    found = set(ID.findall(text))
    for heading in HEADING.findall(text):
        shown = re.sub(r"!?\[([^\]]*)\]\([^)]*\)", r"\1", heading).lower()
        slug = re.sub(r"[^\w\- ]", "", shown).replace(" ", "-")
        name, copy = slug, 0
        while name in found:
            copy += 1
            name = f"{slug}-{copy}"
        found.add(name)
    return found


def links(text):
    text = CODE.sub("", FENCE.sub("", text))
    found = [a or b for a, b in INLINE.findall(text)] + REFERENCE.findall(text)
    return [link for link in found if not ELSEWHERE.match(link)]


def problems(root, base):
    listed = ["ls-files", "-z", "--others", "--exclude-standard"]
    new = git(root, *listed)
    files = {p for p in [*git(root, "ls-files", "-z"), *new] if (root / p).exists()}
    folders = {str(up) for p in files for up in Path(p).parents}
    since = git(root, "diff", "-z", "--name-only", "--diff-filter=d", base)
    changed = sorted(p for p in {*since, *new} if is_document(p) and p in files)
    found = []
    for page in changed:
        for link in links((root / page).read_text(encoding="utf-8")):
            path, _, anchor = link.partition("#")
            path = unquote(path.partition("?")[0])
            target = page
            if path:
                target = posixpath.normpath(posixpath.join(posixpath.dirname(page), path))
            if target not in files and target not in folders:
                found.append(f"{page}: {link}: no such file in the repository")
            elif anchor and is_document(target):
                text = (root / target).read_text(encoding="utf-8")
                if unquote(anchor) not in anchors(text):
                    found.append(f"{page}: {link}: no such heading in {target}")
    return changed, found


def main():
    parser = argparse.ArgumentParser(description="Check changed Markdown's links.")
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parent.parent)
    parser.add_argument("base")
    args = parser.parse_args()
    try:
        changed, found = problems(args.root, args.base)
    except subprocess.CalledProcessError as error:
        sys.exit(f"doc_links: {error.stderr.decode('utf-8', 'replace').strip()}")
    if found:
        sys.exit("\n".join(found))
    print(f"doc_links: {len(changed)} changed document(s), every relative link resolves")


if __name__ == "__main__":
    main()
