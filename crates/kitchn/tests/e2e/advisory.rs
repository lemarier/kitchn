//! `kitchn advisory`: which of an owner's repositories an advisory affects,
//! from the lockfiles and alerts the fake `gh` serves.

use serde_json::{Value, json};

use crate::harness::{Kitchen, Run};

const ID: &str = "GHSA-aaaa-bbbb-cccc";

type Answer = (Vec<String>, String);

fn advisory(ecosystem: &str) -> Answer {
    let out = json!({
        "summary": "Command injection\u{1b}[2J in lodash", "severity": "critical", "withdrawn_at": null,
        "vulnerabilities": [{"package": {"ecosystem": ecosystem, "name": "lodash"},
            "vulnerable_version_range": "< 4.17.21", "first_patched_version": "4.17.21"}]});
    (vec![format!("advisories/{ID}")], out.to_string())
}

/// The owner's repositories, each on `main`, or without commits, one a page.
fn listed(names: &[(&str, bool)]) -> Answer {
    let all: Vec<Value> = names
        .iter()
        .map(|(name, commits)| {
            let branch = commits.then(|| json!({"name": "main"}));
            let node = json!({"nameWithOwner": format!("acme/{name}"), "defaultBranchRef": branch});
            json!({"data": {"repositoryOwner": {"repositories": {"nodes": [node]}}}})
        })
        .collect();
    let args = ["graphql", "owner=acme", "--paginate", "--slurp"]
        .map(str::to_owned)
        .to_vec();
    (args, json!(all).to_string())
}

/// `name`'s files (path, text): its tree, and each file's text.
fn files(name: &str, files: &[(&str, &str)]) -> Vec<Answer> {
    let tree: Vec<Value> = files
        .iter()
        .enumerate()
        .map(|(n, (path, text))| {
            json!({"path": path, "type": "blob", "sha": format!("{name}{n}"), "size": text.len()})
        })
        .collect();
    let mut all = vec![(
        vec![format!("repos/acme/{name}/git/trees/main?recursive=1")],
        json!({"tree": tree, "truncated": false}).to_string(),
    )];
    all.extend(files.iter().enumerate().map(|(n, (_, text))| {
        let blob = format!("repos/acme/{name}/git/blobs/{name}{n}");
        (vec![blob], (*text).to_owned())
    }));
    all
}

/// `name`'s open alerts for lodash, (advisory, manifest, scope), one a page.
fn alerts(name: &str, open: &[(&str, &str, &str)]) -> Answer {
    let all: Vec<Value> = open
        .iter()
        .map(|(id, manifest, scope)| {
            json!([{"security_advisory": {"ghsa_id": id}, "dependency": {
                "package": {"ecosystem": "npm", "name": "lodash"},
                "manifest_path": manifest, "scope": scope}}])
        })
        .collect();
    let endpoint = format!(
        "repos/acme/{name}/dependabot/alerts?state=open&ecosystem=npm&per_page=100&package=lodash"
    );
    let args = ["--paginate", "--slurp", &endpoint].map(str::to_owned);
    (args.to_vec(), json!(all).to_string())
}

/// Runs the command over `answers`, checking that it only read, and only
/// from github.com.
fn run(k: &Kitchen, answers: &[Answer]) -> Run {
    let words: Vec<Vec<&str>> = answers
        .iter()
        .map(|(args, _)| args.iter().map(String::as_str).collect())
        .collect();
    let served: Vec<(&[&str], String)> = words
        .iter()
        .zip(answers)
        .map(|(args, (_, out))| (args.as_slice(), out.clone()))
        .collect();
    k.gh_answers(&served);
    let panes = k.panes().len();
    let out = k.kitchn(&["advisory", ID]);
    assert!(k.gh_writes().is_empty(), "it wrote to GitHub");
    for call in k
        .gh_calls()
        .iter()
        .filter(|c| c.iter().any(|a| a.contains("acme") || a.contains(ID)))
    {
        assert_eq!(
            call.get(..3),
            Some(&["api", "--hostname", "github.com"].map(str::to_owned)[..])
        );
    }
    assert_eq!(k.panes().len(), panes, "it opened a pane");
    out
}

const PNPM: &str = "lockfileVersion: '9.0'

importers:

  .:
    devDependencies:
      lodash:
        specifier: ^4.17.0
        version: 4.17.20

packages:

  lodash@4.17.20:
    resolution: {integrity: sha512-a==}

snapshots:

  lodash@4.17.20: {}
";
const YARN: &str = "# yarn lockfile v1\n\n\nlodash@^4.17.0:\n  version \"4.17.19\"\n";

fn npm(version: &str) -> String {
    json!({"lockfileVersion": 3, "packages": {"node_modules/lodash": {"version": version}}})
        .to_string()
}

fn bun(version: &str) -> String {
    format!(
        "{{\"lockfileVersion\": 1, \"workspaces\": {{\"\": {{\"dependencies\": {{\"lodash\": \"^4\"}},}}}}, \"packages\": {{\"lodash\": [\"lodash@{version}\", \"\", {{}}, \"sha\"],}}}}"
    )
}

/// The report's line about `repo`, its columns one space apart.
fn row(out: &Run, repo: &str) -> String {
    out.stdout
        .lines()
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .find(|l| l.starts_with(repo))
        .unwrap_or_default()
}

#[test]
fn every_affected_repository_is_listed_with_its_version_and_scope() {
    let k = Kitchen::on_github();
    let (old, fixed) = (npm("4.17.20"), npm("4.17.21"));
    let bun = bun("4.17.18");
    let mut answers = vec![
        advisory("npm"),
        listed(&[
            ("web", true),
            ("api", true),
            ("docs", true),
            ("empty", false),
            ("site", true),
            ("till", true),
            ("tools", true),
        ]),
    ];
    answers.extend(files(
        "api",
        &[("package.json", "{}"), ("package-lock.json", &old)],
    ));
    answers.extend(files("web", &[("app/pnpm-lock.yaml", PNPM)]));
    answers.extend(files("site", &[("yarn.lock", YARN)]));
    answers.extend(files("till", &[("bun.lock", &bun)]));
    answers.extend(files(
        "tools",
        &[
            ("package-lock.json", &fixed),
            ("node_modules/x/yarn.lock", YARN),
        ],
    ));
    answers.extend(files("docs", &[("README.md", "Docs")]));
    // Another advisory's alert does not count, and the second page does.
    let other = "GHSA-dddd-eeee-ffff";
    answers.push(alerts(
        "site",
        &[
            (other, "yarn.lock", "runtime"),
            (ID, "yarn.lock", "development"),
        ],
    ));
    answers.push(alerts("tools", &[(other, "package-lock.json", "runtime")]));
    let out = run(&k, &answers).ok("kitchn advisory");
    let fix = "patched in 4.17.21";
    assert_eq!(
        row(&out, "acme/api"),
        format!("acme/api lodash 4.17.20 runtime package-lock.json {fix}")
    );
    assert_eq!(
        row(&out, "acme/web"),
        format!("acme/web lodash 4.17.20 dev app/pnpm-lock.yaml {fix}")
    );
    assert_eq!(
        row(&out, "acme/site"),
        format!("acme/site lodash 4.17.19 dev yarn.lock {fix}")
    );
    assert_eq!(
        row(&out, "acme/till"),
        format!("acme/till lodash 4.17.18 runtime bun.lock {fix}")
    );
    for clean in ["acme/tools", "acme/docs", "acme/empty"] {
        assert_eq!(row(&out, clean), "", "{clean}");
    }
    assert!(
        out.stdout
            .starts_with(&format!("{ID} affects 4 of acme's 7 repositories\n")),
        "{}",
        out.stdout
    );
    assert!(
        out.stdout
            .contains("alerts were read in 2 of the 5 repositories")
    );
    let end = "No repository, pull request or task was changed or started.\n";
    assert!(out.stdout.ends_with(end), "{}", out.stdout);
    assert!(
        !out.stdout.contains('\u{1b}'),
        "GitHub's text drove the terminal"
    );
}

#[test]
fn a_repository_that_cannot_be_read_is_never_called_unaffected() {
    let k = Kitchen::on_github();
    let mut answers = vec![
        advisory("npm"),
        listed(&[
            ("cut", true),
            ("deep", true),
            ("gone", true),
            ("lib", true),
            ("odd", true),
            ("old", true),
        ]),
    ];
    // In `deep` only `a` needs the lodash its packages lack.
    let deep = "lockfileVersion: '9.0'\n\nimporters:\n\n  .:\n    dependencies:\n      a:\n        specifier: ^1.0.0\n        version: 1.0.0\n\npackages:\n\n  a@1.0.0:\n    resolution: {integrity: sha512-a==}\n\nsnapshots:\n\n  a@1.0.0:\n    dependencies:\n      lodash: 4.17.20\n";
    answers.extend(files("deep", &[("pnpm-lock.yaml", deep)]));
    // `cut` lost its packages; `gone` answers nothing at all.
    let cut = PNPM.split("packages:").next().unwrap_or_default();
    answers.extend(files("cut", &[("pnpm-lock.yaml", cut)]));
    answers.extend(files("lib", &[("package.json", "{}")]));
    answers.push(alerts("lib", &[(ID, "package.json", "runtime")]));
    answers.extend(files(
        "odd",
        &[("pnpm-lock.yaml", "lockfileVersion: '99.0'\n")],
    ));
    answers.extend(files("old", &[("bun.lockb", "binary")]));
    let out = run(&k, &answers);
    assert_eq!(out.code, Some(1), "{}\n{}", out.stdout, out.stderr);
    assert!(
        out.stdout.starts_with(&format!(
            "{ID} affects 1 of acme's 6 repositories; 6 not checked in full\n"
        )),
        "{}",
        out.stdout
    );
    // The alert alone tells.
    assert_eq!(
        row(&out, "acme/lib lodash"),
        "acme/lib lodash (version not read) runtime package.json patched in 4.17.21"
    );
    for (repo, why) in [
        (
            "acme/cut:",
            "lodash@4.17.20 is needed and not in its packages",
        ),
        (
            "acme/deep:",
            "lodash@4.17.20 is needed and not in its packages",
        ),
        ("acme/gone:", "gh"),
        ("acme/lib:", "no lockfile"),
        ("acme/odd:", "lockfile version 99.0 is not known"),
        ("acme/old:", "bun.lockb is binary"),
    ] {
        assert!(row(&out, repo).contains(why), "{repo} {}", out.stdout);
    }
}

#[test]
fn an_owner_without_affected_repositories_is_said_so() {
    let k = Kitchen::on_github();
    let out = run(&k, &[advisory("npm"), listed(&[("empty", false)])]).ok("kitchn advisory");
    assert!(
        out.stdout
            .starts_with(&format!("{ID} affects 0 of acme's 1 repositories\n")),
        "{}",
        out.stdout
    );
}

#[test]
fn what_it_cannot_do_is_refused_before_any_repository_is_read() {
    let k = Kitchen::on_github();
    let out = run(&k, &[advisory("pip")]);
    assert_ne!(out.code, Some(0));
    assert!(out.stderr.contains("no npm package"), "{}", out.stderr);
    let calls = k.gh_calls();
    assert!(!calls.iter().any(|c| c.iter().any(|a| a == "graphql")));

    let bad = k.kitchn(&["advisory", "CVE-2021-23337"]);
    assert!(bad.stderr.contains("GHSA-35jh-r3h4-6jhm"), "{}", bad.stderr);
    assert_eq!(k.gh_calls().len(), calls.len());

    let local = Kitchen::new();
    let out = local.kitchn(&["advisory", ID]);
    assert_ne!(out.code, Some(0));
    assert!(out.stderr.contains("reads GitHub only"), "{}", out.stderr);
}

#[test]
fn a_worker_cannot_read_an_owners_repositories() {
    let k = Kitchen::on_github();
    k.start();
    let (id, _, _) = k.cook("Show totals");
    let before = k.gh_calls().len();
    let out = k.kitchn_as(&id, &["advisory", ID]);
    assert_ne!(out.code, Some(0));
    assert!(
        out.stderr.contains("for the owner and the sous-chef"),
        "{}",
        out.stderr
    );
    let made = k.gh_calls().split_off(before);
    assert!(!made.iter().flatten().any(|a| a.starts_with("advisories/")));
}
