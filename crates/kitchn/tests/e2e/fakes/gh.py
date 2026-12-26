#!/usr/bin/env python3
"""A fake `gh` for kitchn's end-to-end tests.

It serves issues and pull requests from `issues.json` and `pulls.json`
(next to it; lists of the objects `gh ... --json` prints) and logs every
call to `gh-calls.jsonl`. Writes (issue or pull request create, edit,
comment, close; an `api` call whose method is not GET, given or implied by
fields as gh does, but a GraphQL query) are recorded in `gh-writes.jsonl`,
with the JSON of an `--input` file, and succeed when they go to the
fixtures' repository; any other write is refused. It runs as
the login in `GH_CONFIG_DIR`'s `hosts.yml` (the login alone), but as gh does
as the token's in GH_TOKEN and the like when one is set, and as nobody
without either; `accounts.json` (login -> {"push", "id", "name", "emails"})
says what `api repos/acme/shop`, `api user` and `api user/emails` answer it. A posted
pull request review answers with its id (9000 and the count of writes) and
page, and `api .../reviews` lists the reviews posted. With a file
`gh-refuse` beside it a write fails untaken; with `gh-lose` it is taken but
its answer is lost. A `--jq` filter is not evaluated: such a
call answers from `answers.json` (a list of {"args": [...], "out": "..."},
matched when every listed word is in the call), else fails like gh with no
network would. kitchn's one status query (`query KitchnStatus`) answers from
`pulls.json` and `default-branch.json`. A `gh-limit.json` makes GitHub refuse
every call for its rate, and one with "only" ("KitchnReview") just the
calls holding that word.

`reviews.json` ({"<number>": {"threads", "reviews", "comments"}}, GraphQL's
own nodes) is what was said on each pull request: the status query counts it,
`query KitchnReview` reads it, and kitchn's reply, resolve and comment writes
change it, as GitHub would.

`api repos/acme/shop/...` also reads pull requests (by number, or by `head`
and `state`), issues (by number, or all), an issue's comments and the labels
(`labels.json`, a list of names), as GitHub's REST API words them; a pull
request or an issue posted with `--input` joins `pulls.json` or
`issues.json`, numbered from the count of writes.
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
            # A thread is named by its id alone: those of the fixtures.
            said = (fixture("reviews.json") or {}).values()
            if any(t["id"] == fields.get("t") for s in said for t in s.get("threads", [])):
                repo = REPO
    if repo is None:
        repo = origin_repo()
    for prefix in ("https://", "http://", "github.com/"):
        repo = repo.removeprefix(prefix)
    return repo.removesuffix(".git")


TOKENS = ("GH_TOKEN", "GITHUB_TOKEN", "GH_ENTERPRISE_TOKEN", "GITHUB_ENTERPRISE_TOKEN")


def runs_as():
    """The login this gh runs as; "" for nobody."""
    for name in TOKENS:
        if os.environ.get(name):
            return os.environ[name].removeprefix("for-")
    try:
        with open(os.path.join(os.environ.get("GH_CONFIG_DIR", "/nowhere"), "hosts.yml")) as f:
            return f.read().strip()
    except OSError:
        return ""


def accounts_call(argv):
    """Answers a call about accounts, or returns None for any other."""
    accounts = fixture("accounts.json") or {}
    login = runs_as()
    if argv[:1] == ["api"] and api_parts(argv)[0] == "user" and value(argv, "--jq") == ".login":
        if not login:
            return fail("HTTP 401: Bad credentials")
        print(login)
        return 0
    if argv[:1] != ["api"] or not accounts:
        return None
    account = accounts.get(login)
    endpoint = argv[1] if len(argv) > 1 else ""
    if endpoint not in (f"repos/{REPO}", "user", "user/emails"):
        return None
    if account is None:
        return fail("api call without an account")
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


def said_on(number):
    """What `reviews.json` holds of a pull request."""
    said = (fixture("reviews.json") or {}).get(str(number), {})
    return {k: said.get(k, []) for k in ("threads", "reviews", "comments")}


def tail(nodes):
    return {"totalCount": len(nodes), "nodes": [{"id": n["id"]} for n in nodes[-1:]]}


def page_of(comments, before):
    """The hundred comments before index `before` (a cursor), as GraphQL pages."""
    end = len(comments) if before is None else int(before)
    start = max(0, end - 100)
    return {"pageInfo": {"hasPreviousPage": start > 0, "startCursor": str(start)}, "nodes": comments[start:end]}


def older_answer(argv):
    """Answers `query KitchnOlder`."""
    fields = api_parts(argv)[1]
    page = page_of(said_on(fields["p"])["comments"], fields["c"])
    print(json.dumps({"data": {"repository": {"pullRequest": {"comments": page}}}}))
    return 0


def said_answer(argv):
    """Answers `query KitchnReview` from `reviews.json`."""
    number = api_parts(argv)[1]["p"]
    said = said_on(number)
    threads = [{**t, "opening": {"nodes": t["comments"]["nodes"][:1]},
                "comments": {"nodes": t["comments"]["nodes"][-50:]}} for t in said["threads"]]
    states = {str(p["number"]): p.get("state") for p in fixture("pulls.json") or []}
    print(json.dumps({"data": {"repository": {"pullRequest": {
        "state": states.get(number) or "OPEN", "reviewThreads": {"totalCount": len(threads), "nodes": threads[-100:]},
        "reviews": {"nodes": said["reviews"]}, "comments": page_of(said["comments"], None)}}}}))
    return 0


def review_write(argv, count, given):
    """Makes a reply, resolve or comment write in `reviews.json`: GitHub's
    answer to it, or None when the write is none of them."""
    endpoint, fields = api_parts(argv)
    query = fields.get("query", "")
    everything = fixture("reviews.json") or {}
    threads = {t["id"]: (n, t) for n, said in everything.items() for t in said.get("threads", [])}

    def mine(number, kind):
        return {"id": f"{kind}_kitchn{count}", "body": fields.get("b", fields.get("body", (given or {}).get("body"))),
                "url": f"https://github.com/{REPO}/pull/{number}#{kind}{count}", "state": "SUBMITTED",
                "viewerDidAuthor": True, "author": {"__typename": "User", "login": "owner"}}

    if "mutation KitchnReply(" in query:
        number, thread = threads[fields["t"]]
        made = mine(number, "PRRC")
        thread["comments"]["nodes"].append(made)
        everything[number].setdefault("reviews", []).append(
            {**mine(number, "PRR"), "body": "", "state": "COMMENTED", "comments": {"totalCount": 1}})
        answer = {"data": {"addPullRequestReviewThreadReply": {"comment": {"url": made["url"]}}}}
    elif "mutation KitchnResolve(" in query:
        threads[fields["t"]][1]["isResolved"] = True
        answer = {"data": {"resolveReviewThread": {"thread": {"isResolved": True}}}}
    elif re.fullmatch(rf"repos/{REPO}/issues/\d+/comments", endpoint):
        number = endpoint.split("/")[-2]
        made = mine(number, "IC")
        everything.setdefault(number, {}).setdefault("comments", []).append(made)
        answer = {"html_url": made["url"]}
    else:
        return None
    with open(os.path.join(HERE, "reviews.json"), "w") as f:
        json.dump(everything, f)
    return answer


def rest_issue(i, kind):
    """An issue or pull request of the fixtures as the REST API words it."""
    said = said_on(i["number"])
    author = i.get("author") or {}
    return {
        "number": i["number"], "title": i.get("title", ""), "body": i.get("body"),
        "state": "open" if i.get("state", "OPEN") == "OPEN" else "closed",
        "html_url": i.get("url") or f"https://github.com/{REPO}/{kind}/{i['number']}",
        "user": {"login": author.get("login", "someone")}, "labels": i.get("labels", []),
        "comments": len(said["comments"]), "draft": i.get("isDraft", False),
        "created_at": i.get("createdAt", "2026-12-01T10:00:00Z"),
        "head": {"ref": i.get("headRefName", ""), "sha": i.get("headRefOid", "")},
        "base": {"ref": i.get("baseRefName", "main")},
    }


def rest_read(argv):
    """Answers a REST read of the fixtures' repository, or None."""
    endpoint, fields = api_parts(argv)
    path = endpoint.removeprefix(f"repos/{REPO}/")
    if path == endpoint or "--jq" in argv:
        return None
    pulls = [rest_issue(p, "pull") for p in fixture("pulls.json")]
    issues = [rest_issue(i, "issues") for i in fixture("issues.json")]
    size, page = int(fields.get("per_page", 30)), int(fields.get("page", 1))
    paged = lambda found: found[(page - 1) * size : page * size]
    if path == "pulls":
        branch = fields.get("head", "").partition(":")[2]
        out = paged([p for p in pulls if p["head"]["ref"] == branch and p["state"] == fields.get("state", "open")
                     and p["base"]["ref"] == fields.get("base", p["base"]["ref"])])
    elif path == "issues":
        out = paged(sorted(issues, key=lambda i: -i["number"]))
    elif path == "labels":
        out = paged([{"name": n} for n in fixture("labels.json")])
    elif re.fullmatch(r"issues/\d+/comments", path):
        said = said_on(path.split("/")[1])["comments"]
        out = paged([{"body": c.get("body", ""), "html_url": c.get("url"), "created_at": "2026-12-02T10:00:00Z",
                      "user": {"login": (c.get("author") or {}).get("login", "someone")}} for c in said])
    elif re.fullmatch(r"(issues|pulls)/\d+", path):
        kind, number = path.split("/")
        found = pulls + (issues if kind == "issues" else [])
        out = next((i for i in found if i["number"] == int(number)), None)
        if out is None:
            sys.stderr.write("gh: Not Found (HTTP 404)\n")
            return 1
    else:
        return None
    print(json.dumps(out))
    return 0


def rest_write(argv, count, given):
    """Adds a posted pull request or issue to the fixtures: GitHub's answer,
    or None when the write is neither."""
    path = api_parts(argv)[0].removeprefix(f"repos/{REPO}/")
    if given is None or path not in ("pulls", "issues"):
        return None
    number = 1000 + count
    item = {"number": number, "title": given["title"], "body": given["body"], "state": "OPEN",
            "author": {"login": runs_as()}}
    if path == "pulls":
        bare = os.path.join(HERE, "..", "remote", "shop.git")
        head = subprocess.run(["git", "-C", bare, "rev-parse", f"refs/heads/{given['head']}"],
                              capture_output=True, text=True).stdout.strip()
        item |= {"headRefName": given["head"], "headRefOid": head, "baseRefName": given["base"],
                 "isDraft": given["draft"], "url": f"https://github.com/{REPO}/pull/{number}"}
    else:
        item |= {"labels": [{"name": n} for n in given.get("labels", [])]}
    items = fixture(f"{path}.json") + [item]
    with open(os.path.join(HERE, f"{path}.json"), "w") as f:
        json.dump(items, f)
    return rest_issue(item, "pull" if path == "pulls" else "issues")


def pull_node(p):
    """A pull request of `pulls.json` as kitchn's status query reads it."""
    said = said_on(p["number"])
    return {
        "reviews": tail(said["reviews"]), "comments": tail(said["comments"]),
        "number": p["number"], "title": p.get("title", ""), "url": p.get("url", ""),
        "state": p.get("state", "OPEN"), "isDraft": p.get("isDraft", False),
        "headRefOid": p["headRefOid"], "headRefName": p.get("headRefName", ""),
        "isCrossRepository": p.get("isCrossRepository", False),
        "baseRefName": p.get("baseRefName", "main"),
        "updatedAt": p.get("updatedAt", time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())),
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
        of = [p for p in pulls if p.get("headRefName") == fields[alias]]
        repo[alias] = {"nodes": [pull_node(p) for p in of[-1:]]}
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
    if limit.get("only", "") not in " ".join(argv):
        return None
    if "-i" in argv:
        heads = "".join(f"{k}: {v}\r\n" for k, v in limit["headers"].items())
        print(f"HTTP/2.0 {limit['status']} Refused\n{heads}\r")
        print(json.dumps({"message": limit["message"]}))
    sys.stderr.write(f"gh: {limit['message']} (HTTP {limit['status']})\n")
    return 1


def main():
    argv = sys.argv[1:]
    append("gh-calls.jsonl", {"argv": argv, "login": runs_as()})
    refused = limited(argv)
    if refused is not None:
        return refused
    if argv[:1] == ["api"] and "query KitchnStatus(" in api_parts(argv)[1].get("query", ""):
        return status(argv)
    if argv[:1] == ["api"] and "query KitchnReview(" in api_parts(argv)[1].get("query", ""):
        return said_answer(argv)
    if argv[:1] == ["api"] and "query KitchnOlder(" in api_parts(argv)[1].get("query", ""):
        return older_answer(argv)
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
        made = None
        if argv[:1] == ["api"]:
            made = review_write(argv, count, entry.get("input")) or rest_write(argv, count, entry.get("input"))
        if os.path.exists(os.path.join(HERE, "gh-lose")):
            return fail("the connection closed before an answer came")
        if made is not None:
            print(json.dumps(made))
        elif argv[:2] == ["issue", "create"]:
            print(f"https://github.com/acme/shop/issues/{1000 + count}")
        elif argv[:1] == ["api"] and api_parts(argv)[0].endswith("/reviews"):
            number = api_parts(argv)[0].split("/")[-2]
            review = 9000 + count
            print(json.dumps({"id": review, "html_url":
                f"https://github.com/acme/shop/pull/{number}#pullrequestreview-{review}"}))
        return 0
    if argv[:1] == ["api"] and api_parts(argv)[0].split("?")[0].endswith("/reviews"):
        return reviews(api_parts(argv)[0].split("?")[0])
    if argv[:1] == ["api"]:
        read = rest_read(argv)
        if read is not None:
            return read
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
