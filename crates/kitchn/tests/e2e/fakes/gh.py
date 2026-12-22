#!/usr/bin/env python3
"""A fake `gh` for kitchn's end-to-end tests.

It serves issues and pull requests from `issues.json` and `pulls.json`
(next to it; lists of the objects `gh ... --json` prints) and logs every
call to `gh-calls.jsonl`. Writes (issue or pull request create, edit,
comment, close; an `api` call whose method is not GET, given or implied by
fields as gh does, but a GraphQL query) are recorded in `gh-writes.jsonl`,
with the JSON of an `--input` file, and succeed when they go to the
fixtures' repository; any other write is refused. Accounts come from
`accounts.json` (login -> {"push", "id", "name", "emails"}): `auth status
--json hosts` lists them, `auth token --user <login>` prints the stand-in
token `for-<login>`, and `api repos/acme/shop`, `api user` and `api
user/emails` answer as the account whose token is in GH_TOKEN. A posted
pull request review answers with its id (9000 and the count of writes) and
page, and `api .../reviews` lists the reviews posted. With a file
`gh-refuse` beside it a write fails untaken; with `gh-lose` it is taken but
its answer is lost. A `--jq` filter is not evaluated: such a
call answers from `answers.json` (a list of {"args": [...], "out": "..."},
matched when every listed word is in the call), else fails like gh with no
network would. kitchn's one status query (`query KitchnStatus`) answers from
`pulls.json` and `default-branch.json`. A `gh-limit.json` makes GitHub refuse
every call for its rate.
"""

import fcntl
import json
import os
import re
import subprocess
import sys
import time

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


def accounts_call(argv):
    """Answers a call about accounts, or returns None for any other."""
    accounts = fixture("accounts.json") or {}
    if argv[:2] == ["auth", "status"] and "--json" in argv:
        listed = [{"login": l, "active": i == 0, "state": "success"}
                  for i, l in enumerate(accounts)]
        print(json.dumps({"hosts": {"github.com": listed}}))
        return 0
    if argv[:2] == ["auth", "token"]:
        login = value(argv, "--user")
        if login not in accounts:
            return fail(f"not logged in to {login}")
        print(f"for-{login}")
        return 0
    if argv[:1] != ["api"] or not accounts:
        return None
    token = os.environ.get("GH_TOKEN", "")
    login = token.removeprefix("for-")
    account = accounts.get(login)
    endpoint = argv[1] if len(argv) > 1 else ""
    if endpoint not in (f"repos/{REPO}", "user", "user/emails"):
        return None
    if account is None:
        return fail("api call without an account's token")
    if endpoint == f"repos/{REPO}":
        print(json.dumps({"full_name": REPO, "permissions": {"push": account.get("push", False), "pull": True}}))
    elif endpoint == "user":
        if account.get("user") is False:
            return fail("HTTP 502: GitHub did not answer")
        print(json.dumps({"id": account.get("id", 1), "login": login, "name": account.get("name")}))
    elif endpoint == "user/emails":
        if "emails" not in account:
            return fail("HTTP 404: the token has no user:email scope")
        print(json.dumps(account["emails"]))
    else:
        return None
    return 0


def view(items, argv, what):
    number = int(argv[2])
    item = next((i for i in items if i.get("number") == number), None)
    if item is None:
        return fail(f"no {what} #{number} in the fixtures")
    fields = value(argv, "--json")
    shown = {k: item[k] for k in fields.split(",") if k in item} if fields else item
    print(json.dumps(shown))
    return 0


def reviews(endpoint):
    """The reviews posted to `endpoint`, as GitHub lists them."""
    found = []
    try:
        lines = open(os.path.join(HERE, "gh-writes.jsonl")).read().splitlines()
    except FileNotFoundError:
        lines = []
    for at, line in enumerate(lines, start=1):
        w = json.loads(line)
        if endpoint in w["argv"] and "input" in w:
            found.append({"id": 9000 + at, "commit_id": w["input"]["commit_id"],
                          "body": w["input"]["body"], "user": {"login": "owner"},
                          "html_url": f"https://github.com/acme/shop/pull/{endpoint.split('/')[-2]}#pullrequestreview-{9000 + at}"})
    print(json.dumps(found))
    return 0


def rollup(checks):
    """`gh ... --json`'s list of checks as GraphQL's rollup of them."""
    if not checks:
        return None
    ends = [c.get("conclusion") or c.get("state") for c in checks]
    if any(e in ("FAILURE", "ERROR") for e in ends):
        state = "FAILURE"
    elif all(ends):
        state = "SUCCESS"
    else:
        state = "PENDING"
    return {"state": state, "contexts": {"totalCount": len(checks), "nodes": checks}}


def pull_node(p):
    """A pull request of `pulls.json` as kitchn's status query reads it."""
    return {
        "number": p["number"], "title": p.get("title", ""), "url": p.get("url", ""),
        "state": p.get("state", "OPEN"), "isDraft": p.get("isDraft", False),
        "headRefOid": p["headRefOid"], "headRefName": p.get("headRefName", ""),
        "isCrossRepository": p.get("isCrossRepository", False),
        "baseRefName": p.get("baseRefName", "main"),
        "files": {"nodes": [{"path": f} for f in p.get("files", [])[:100]]},
        "reviewDecision": p.get("reviewDecision"), "mergeable": p.get("mergeable", "UNKNOWN"),
        "additions": p.get("additions", 0), "deletions": p.get("deletions", 0),
        "changedFiles": p.get("changedFiles", 0),
        "latestReviews": {"nodes": p.get("latestReviews", [])},
        "statusCheckRollup": rollup(p.get("statusCheckRollup")),
    }


def status(argv):
    """Answers kitchn's one status query from `pulls.json` and
    `default-branch.json` ({"name", "oid", "checks"}): exit 1 beside the
    answer when it names a pull request there is none of, as gh does."""
    fields = api_parts(argv)[1]
    query = fields["query"]
    pulls = fixture("pulls.json")
    main = fixture("default-branch.json") or {"name": "main", "oid": "0" * 40, "checks": []}
    repo = {
        "defaultBranchRef": {"name": main["name"], "target": {
            "oid": main["oid"], "statusCheckRollup": rollup(main["checks"])}},
        "pullRequests": {"nodes": [pull_node(p) for p in pulls if p.get("state") == "OPEN"]},
    }
    errors = []
    for number in map(int, re.findall(r"\bp(\d+):pullRequest\(", query)):
        found = next((p for p in pulls if p["number"] == number), None)
        repo[f"p{number}"] = pull_node(found) if found else None
        if not found:
            errors.append({"type": "NOT_FOUND", "path": ["repository", f"p{number}"],
                           "message": f"Could not resolve to a PullRequest with the number of {number}."})
    for alias in re.findall(r"\b(b\d+):pullRequests\(", query):
        of = [p["number"] for p in pulls if p.get("headRefName") == fields[alias]]
        repo[alias] = {"nodes": [{"number": n} for n in of[-1:]]}
    answer = {"data": {"repository": repo}}
    if errors:
        answer["errors"] = errors
    if "-i" in argv:
        print("HTTP/2.0 200 OK\nX-Ratelimit-Limit: 5000\r\nX-Ratelimit-Remaining: 4999\r\n"
              f"X-Ratelimit-Reset: {int(time.time()) + 3600}\r\n\r")
    print(json.dumps(answer))
    return 1 if errors else 0


def limited(argv):
    """With a `gh-limit.json` ({"status", "headers", "message"}), GitHub
    refuses every call that reaches it, as gh shows it; else None."""
    limit = fixture("gh-limit.json")
    if not limit or argv[:1] in (["auth"], ["config"]):
        return None
    if "-i" in argv:
        heads = "".join(f"{k}: {v}\r\n" for k, v in limit["headers"].items())
        print(f"HTTP/2.0 {limit['status']} Refused\n{heads}\r")
        print(json.dumps({"message": limit["message"]}))
    sys.stderr.write(f"gh: {limit['message']} (HTTP {limit['status']})\n")
    return 1


def main():
    argv = sys.argv[1:]
    append("gh-calls.jsonl", {"argv": argv, "token": os.environ.get("GH_TOKEN", "")})
    refused = limited(argv)
    if refused is not None:
        return refused
    if argv[:1] == ["api"] and "query KitchnStatus(" in api_parts(argv)[1].get("query", ""):
        return status(argv)
    answered = accounts_call(argv)
    if answered is not None:
        return answered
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
        entry = {"argv": argv, "repo": repo}
        given = value(argv, "--input")
        if given is not None:
            with open(given) as f:
                entry["input"] = json.load(f)
        if os.path.exists(os.path.join(HERE, "gh-refuse")):
            return fail("HTTP 502: the write did not go through")
        append("gh-writes.jsonl", entry)
        count = sum(1 for _ in open(os.path.join(HERE, "gh-writes.jsonl")))
        if os.path.exists(os.path.join(HERE, "gh-lose")):
            return fail("the connection closed before an answer came")
        if argv[:2] == ["issue", "create"]:
            print(f"https://github.com/acme/shop/issues/{1000 + count}")
        elif argv[:1] == ["api"] and api_parts(argv)[0].endswith("/reviews"):
            number = api_parts(argv)[0].split("/")[-2]
            review = 9000 + count
            print(json.dumps({"id": review, "html_url":
                f"https://github.com/acme/shop/pull/{number}#pullrequestreview-{review}"}))
        return 0
    if argv[:1] == ["api"] and api_parts(argv)[0].split("?")[0].endswith("/reviews"):
        return reviews(api_parts(argv)[0].split("?")[0])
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
