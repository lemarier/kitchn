#!/usr/bin/env python3
"""A fake `gh` for kitchn's end-to-end tests.

It serves issues and pull requests from `issues.json` and `pulls.json`
(next to it; lists of the objects `gh ... --json` prints) and logs every
call to `gh-calls.jsonl`. Writes (issue or pull request create, edit,
comment, close; an `api` call whose method is not GET, given or implied by
fields as gh does, but a GraphQL query) are recorded in `gh-writes.jsonl`
and succeed when they go to the fixtures' repository; any other write is
refused. A `--jq` filter is not evaluated: such a
call answers from `answers.json` (a list of {"args": [...], "out": "..."},
matched when every listed word is in the call), else fails like gh with no
network would.
"""

import fcntl
import json
import os
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
WRITES = {"create", "edit", "comment", "close", "reopen", "merge", "review"}


def append(name, entry):
    with open(os.path.join(HERE, "gh.lock"), "w") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        with open(os.path.join(HERE, name), "a") as f:
            f.write(json.dumps(entry) + "\n")


def fixture(name):
    try:
        with open(os.path.join(HERE, name)) as f:
            return json.load(f)
    except FileNotFoundError:
        return []


def value(argv, *names):
    for i, a in enumerate(argv):
        if a in names and i + 1 < len(argv):
            return argv[i + 1]
        for n in names:
            if a.startswith(n + "="):
                return a[len(n) + 1 :]
    return None


def fail(message):
    sys.stderr.write(f"fake gh: {message}\n")
    return 1


# The fixtures' repository: a write anywhere else is refused.
REPO = "acme/shop"


# `gh api` options that take a value: the endpoint is the first other word.
API_VALUED = {
    "--hostname", "-X", "--method", "-H", "--header", "-f", "--raw-field",
    "-F", "--field", "--input", "-q", "--jq", "-t", "--template", "-p",
    "--preview", "--cache",
}
FIELD = {"-f", "--raw-field", "-F", "--field"}


def api_parts(argv):
    """An api call's endpoint and its fields ({key: value})."""
    endpoint, fields = None, {}
    rest = iter(argv[1:])
    for a in rest:
        name, eq, inline = a.partition("=")
        if a.startswith("-") and name in API_VALUED:
            v = inline if eq else next(rest, "")
            if name in FIELD:
                key, _, val = v.partition("=")
                fields[key] = val
        elif not a.startswith("-") and endpoint is None:
            endpoint = a
    return endpoint or "", fields


def api_writes(argv):
    """Whether an api call writes: a method other than GET, or fields
    (gh then POSTs) to anything but a GraphQL query."""
    endpoint, fields = api_parts(argv)
    method = value(argv, "--method", "-X")
    if endpoint == "graphql":
        return "mutation" in fields.get("query", "")
    if method is not None:
        return method.upper() != "GET"
    return bool(fields)


def origin_repo():
    origin = subprocess.run(
        ["git", "remote", "get-url", "origin"], capture_output=True, text=True
    ).stdout.strip()
    return origin.split(":", 1)[-1] if origin.startswith("git@") else origin


def destination(argv):
    """The owner/name a write goes to: -R/--repo; for api, the path's
    repos/OWNER/NAME ({owner}/{repo} is the cwd's origin, as gh fills it)
    or a GraphQL mutation's owner and name fields (o/n, owner/name), else
    no repository; otherwise the cwd's origin, as gh infers it."""
    repo = value(argv, "-R", "--repo")
    if repo is None and argv[:1] == ["api"]:
        endpoint, fields = api_parts(argv)
        parts = endpoint.lstrip("/").split("/")
        if parts[:1] == ["repos"] and len(parts) >= 3:
            repo = "/".join(parts[1:3])
            if repo == "{owner}/{repo}":
                repo = origin_repo()
        else:
            owner = fields.get("o", fields.get("owner"))
            name = fields.get("n", fields.get("name"))
            repo = f"{owner}/{name}" if owner and name else ""
    if repo is None:
        repo = origin_repo()
    for prefix in ("https://", "http://", "github.com/"):
        repo = repo.removeprefix(prefix)
    return repo.removesuffix(".git")


def view(items, argv, what):
    number = int(argv[2])
    item = next((i for i in items if i.get("number") == number), None)
    if item is None:
        return fail(f"no {what} #{number} in the fixtures")
    fields = value(argv, "--json")
    shown = {k: item[k] for k in fields.split(",") if k in item} if fields else item
    print(json.dumps(shown))
    return 0


def main():
    argv = sys.argv[1:]
    append("gh-calls.jsonl", {"argv": argv})
    for answer in fixture("answers.json"):
        if all(word in argv for word in answer["args"]):
            sys.stdout.write(answer["out"])
            return answer.get("exit", 0)
    if (argv[1:2] and argv[1] in WRITES and argv[0] in ("issue", "pr")) or (
        argv[:1] == ["api"] and api_writes(argv)
    ):
        repo = destination(argv)
        if repo != REPO:
            return fail(f"a write to {repo or 'no repository'}, not {REPO}")
        append("gh-writes.jsonl", {"argv": argv, "repo": repo})
        if argv[:2] == ["issue", "create"]:
            number = 1000 + sum(1 for _ in open(os.path.join(HERE, "gh-writes.jsonl")))
            print(f"https://github.com/acme/shop/issues/{number}")
        return 0
    if "--jq" in argv:
        return fail("no answer for a --jq call: " + " ".join(argv))
    if argv[:2] == ["issue", "view"]:
        return view(fixture("issues.json"), argv, "issue")
    if argv[:2] == ["pr", "view"]:
        return view(fixture("pulls.json"), argv, "pull request")
    if argv[:2] == ["issue", "list"]:
        print(json.dumps([i for i in fixture("issues.json") if i.get("state") == "OPEN"]))
        return 0
    if argv[:2] == ["pr", "list"]:
        print(json.dumps([p for p in fixture("pulls.json") if p.get("state") == "OPEN"]))
        return 0
    if argv[:2] == ["auth", "status"]:
        return 0
    return fail("unsupported call: " + " ".join(argv))


if __name__ == "__main__":
    sys.exit(main())
