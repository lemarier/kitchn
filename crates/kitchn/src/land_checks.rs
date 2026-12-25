//! The fixed checks `kitchn land` runs on every commit it would push: the
//! subject, attribution, names that must stay in the house, secrets, and
//! bodies that tell the review's story instead of the change's.

use std::fmt;

/// One commit as landing reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Commit {
    /// Its full hash.
    pub sha: String,
    /// Its whole message: the subject, then the body.
    pub message: String,
    /// The lines it adds.
    pub added: Vec<Added>,
}

/// A line a commit adds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Added {
    /// The file, as the diff names it.
    pub file: String,
    /// Its line number in the new file.
    pub line: u32,
    /// The line, without the leading `+`.
    pub text: String,
}

/// Which rule a line breaks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rule {
    /// The subject is not a Conventional Commit of at most 72 characters.
    Subject,
    /// The message credits an AI tool or links an agent's session.
    Attribution,
    /// A name from the house's deny list.
    Name(String),
    /// Something that looks like a credential, of this kind.
    Secret(&'static str),
    /// The body talks about the review process (this word).
    Process(String),
}

impl fmt::Display for Rule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Subject => {
                f.write_str("not a Conventional Commit subject of at most 72 characters")
            }
            Self::Attribution => f.write_str("AI attribution"),
            Self::Name(name) => write!(f, "names {name:?}, on the house's deny list"),
            Self::Secret(kind) => write!(f, "looks like a {kind}"),
            Self::Process(word) => write!(
                f,
                "the body talks about the review ({word:?}): say why the code changes"
            ),
        }
    }
}

/// Where in a commit a rule was broken.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    /// The message, at this line (from 1).
    Message(usize),
    /// An added line of a file.
    File(String, u32),
}

impl fmt::Display for Place {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Message(n) => write!(f, "message line {n}"),
            Self::File(file, n) => write!(f, "{file}:{n}"),
        }
    }
}

/// One broken rule: the commit, where, and the line (withheld for secrets).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    /// The commit's full hash.
    pub sha: String,
    /// The rule.
    pub rule: Rule,
    /// Where.
    pub place: Place,
    /// The offending line, cut short; empty for a secret, which is not repeated.
    pub line: String,
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let short = self.sha.get(..12).unwrap_or(&self.sha);
        write!(f, "{short} {}: {}", self.place, self.rule)?;
        if !self.line.is_empty() {
            write!(f, ": {}", self.line)?;
        }
        Ok(())
    }
}

/// The longest line a problem quotes, in characters.
const QUOTE_CHARS: usize = 120;

fn quote(line: &str) -> String {
    let line = line.trim();
    if line.chars().count() <= QUOTE_CHARS {
        return line.to_owned();
    }
    let mut cut: String = line.chars().take(QUOTE_CHARS).collect();
    cut.push('…');
    cut
}

/// Text in a message line (lowercased) that credits an AI tool or links an
/// agent's session.
const ATTRIBUTION: &[&str] = &[
    "co-authored-by:",
    "generated with",
    "\u{1f916}",
    "claude.ai/code/session",
    "claude-session:",
    "chatgpt.com/codex",
];

/// Phrases (lowercased, whole words) that tell the review's story in a
/// body. kitchn's own terms (the sous-chef, an inspection, an order, a
/// reviewer and its reviews at the review desk) are not among them: they
/// name roles, commands and features, which bodies describe freely.
const PROCESS_PHRASES: &[&str] = &[
    "review round",
    "review rounds",
    "review finding",
    "review findings",
    "inspection finding",
    "inspection findings",
    "addressed feedback",
    "addressed the feedback",
    "per review",
];

/// Words that make a neighbouring "round" a review round: a number after
/// it ("round 2") or an ordinal before it ("second round").
const ROUND_NUMBERS: &[&str] = &["one", "two", "three", "four", "five"];
const ROUND_ORDINALS: &[&str] = &[
    "first", "second", "third", "fourth", "fifth", "another", "final",
];

/// Who asks for changes in a review of the branch.
const ASKERS: &[&str] = &[
    "review",
    "reviewer",
    "inspection",
    "inspector",
    "pass",
    "sous-chef",
];

/// How they ask. Alone these say nothing: a task can be "marked as ordered".
const ASKED: &[&str] = &["asked", "requested", "ordered"];

/// "as the review asked" or "as ordered by the sous-chef" in `words`, when
/// it starts before `end`.
fn as_asked(words: &[&str], end: usize) -> Option<String> {
    const BETWEEN: &[&str] = &["the", "a", "by", "in", "during"];
    let starts = words.iter().enumerate().take(end);
    starts.filter(|(_, w)| **w == "as").find_map(|(i, _)| {
        let mut after = words
            .iter()
            .skip(i.saturating_add(1))
            .filter(|w| !BETWEEN.contains(w));
        let (one, two) = (after.next()?, after.next()?);
        let asked = (ASKERS.contains(one) && ASKED.contains(two))
            || (ASKED.contains(one) && ASKERS.contains(two));
        asked.then(|| format!("as {one} {two}"))
    })
}

/// The words of a message line, lowercased.
fn words_of(lower: &str) -> Vec<&str> {
    lower
        .split(|c: char| !(c.is_alphanumeric() || c == '-'))
        .filter(|w| !w.is_empty())
        .collect()
}

/// The process phrase in `line`, if any; one that names who asked may end
/// on the `next` line.
fn process_talk(line: &str, next: &str) -> Option<String> {
    let lower = line.to_lowercase();
    let words = words_of(&lower);
    let below = next.to_lowercase();
    let both = [words.as_slice(), &words_of(&below)].concat();
    if let Some(p) = as_asked(&both, words.len()) {
        return Some(p);
    }
    let spaced = format!(" {} ", words.join(" "));
    if let Some(p) = PROCESS_PHRASES
        .iter()
        .find(|p| spaced.contains(&format!(" {p} ")))
    {
        return Some((*p).to_owned());
    }
    words.iter().enumerate().find_map(|(i, w)| {
        if !matches!(*w, "round" | "rounds") {
            return None;
        }
        let after = words.get(i.saturating_add(1)).copied();
        let before = i.checked_sub(1).and_then(|b| words.get(b)).copied();
        let numbered = after
            .is_some_and(|a| a.chars().all(|c| c.is_ascii_digit()) || ROUND_NUMBERS.contains(&a));
        let ordinal = before.is_some_and(|b| ROUND_ORDINALS.contains(&b));
        match (before, after) {
            (Some(b), _) if ordinal => Some(format!("{b} {w}")),
            (_, Some(a)) if numbered => Some(format!("{w} {a}")),
            _ => None,
        }
    })
}

/// A credential prefix, the fewest characters after it, and its kind.
const TOKENS: &[(&str, usize, &str)] = &[
    ("ghp_", 36, "GitHub token"),
    ("gho_", 36, "GitHub token"),
    ("ghu_", 36, "GitHub token"),
    ("ghs_", 36, "GitHub token"),
    ("ghr_", 36, "GitHub token"),
    ("github_pat_", 22, "GitHub token"),
    ("glpat-", 20, "GitLab token"),
    ("sk-ant-", 20, "Anthropic key"),
    ("xoxb-", 10, "Slack token"),
    ("xoxp-", 10, "Slack token"),
];

/// The five dashes around a PEM header. The markers are assembled from it
/// at run time, so no line of this file looks like a key header to the
/// detector it defines.
const DASHES: &str = "-----";

fn token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

/// The kind of credential `line` seems to hold, if any.
#[must_use]
pub fn secret_kind(line: &str) -> Option<&'static str> {
    let begin = [DASHES, "BEGIN"].concat();
    let private = ["PRIVATE KEY", DASHES].concat();
    if line.contains(&begin) && line.contains(&private) {
        return Some("private key");
    }
    for (prefix, min, kind) in TOKENS {
        for (at, _) in line.match_indices(prefix) {
            let starts_word = line
                .get(..at)
                .and_then(|before| before.chars().next_back())
                .is_none_or(|c| !token_char(c));
            let tail = line
                .get(at.saturating_add(prefix.len())..)
                .unwrap_or_default()
                .chars()
                .take_while(|c| token_char(*c))
                .count();
            if starts_word && tail >= *min {
                return Some(kind);
            }
        }
    }
    for (at, _) in line.match_indices("AKIA") {
        let starts_word = line
            .get(..at)
            .and_then(|before| before.chars().next_back())
            .is_none_or(|c| !c.is_ascii_alphanumeric());
        let rest = line.get(at.saturating_add(4)..).unwrap_or_default();
        let key: Vec<char> = rest.chars().take(17).collect();
        let sixteen = key
            .iter()
            .take(16)
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit());
        let ends = key.get(16).is_none_or(|c| !c.is_ascii_alphanumeric());
        if starts_word && key.len() >= 16 && sixteen && ends {
            return Some("AWS key");
        }
    }
    None
}

/// The first deny-listed name in `line`, case ignored.
fn denied<'a>(line: &str, deny: &'a [String]) -> Option<&'a str> {
    let lower = line.to_lowercase();
    deny.iter()
        .map(|n| n.trim())
        .filter(|n| !n.is_empty())
        .find(|n| lower.contains(&n.to_lowercase()))
}

/// Every problem in `commits`, in their order: the message first, then the
/// lines each adds. `deny` is the house's deny list.
#[must_use]
pub fn check(commits: &[Commit], deny: &[String]) -> Vec<Problem> {
    let mut out = Vec::new();
    for c in commits {
        let problem = |rule: Rule, place: Place, line: &str| Problem {
            sha: c.sha.clone(),
            line: match rule {
                Rule::Secret(_) => String::new(),
                Rule::Subject | Rule::Attribution | Rule::Name(_) | Rule::Process(_) => quote(line),
            },
            rule,
            place,
        };
        let subject = c.message.lines().next().unwrap_or_default();
        if !crate::push::conventional(subject) {
            out.push(problem(Rule::Subject, Place::Message(1), subject));
        }
        for (n, line) in (1..).zip(c.message.lines()) {
            let lower = line.to_lowercase();
            if ATTRIBUTION.iter().any(|a| lower.contains(a)) {
                out.push(problem(Rule::Attribution, Place::Message(n), line));
            }
            if let Some(name) = denied(line, deny) {
                out.push(problem(
                    Rule::Name(name.to_owned()),
                    Place::Message(n),
                    line,
                ));
            }
            if let Some(kind) = secret_kind(line) {
                out.push(problem(Rule::Secret(kind), Place::Message(n), line));
            }
            if n > 1
                && let Some(word) = process_talk(line, c.message.lines().nth(n).unwrap_or_default())
            {
                out.push(problem(Rule::Process(word), Place::Message(n), line));
            }
        }
        for a in &c.added {
            let place = || Place::File(a.file.clone(), a.line);
            if let Some(name) = denied(&a.text, deny) {
                out.push(problem(Rule::Name(name.to_owned()), place(), &a.text));
            }
            if let Some(kind) = secret_kind(&a.text) {
                out.push(problem(Rule::Secret(kind), place(), &a.text));
            }
        }
    }
    out
}

/// The lines a `git diff-tree -p --unified=0` adds, with their file and new
/// line number. A `+++` line is a file header only right after a `---` one,
/// so an added line that starts with `++` stays an added line.
#[must_use]
pub fn parse_diff(diff: &str) -> Vec<Added> {
    let mut out = Vec::new();
    let mut file: Option<String> = None;
    let mut next: u32 = 0;
    let mut after_old_header = false;
    for line in diff.lines() {
        if after_old_header && let Some(path) = line.strip_prefix("+++ ") {
            after_old_header = false;
            file =
                (path != "/dev/null").then(|| path.strip_prefix("b/").unwrap_or(path).to_owned());
            continue;
        }
        after_old_header = line.starts_with("--- ");
        if after_old_header {
            continue;
        }
        if let Some(hunk) = line.strip_prefix("@@ ") {
            next = hunk
                .split_whitespace()
                .find_map(|p| p.strip_prefix('+'))
                .and_then(|p| p.split(',').next())
                .and_then(|n| n.parse().ok())
                .unwrap_or(0);
        } else if line.starts_with("diff --git ") {
            file = None;
        } else if let (Some(text), Some(f)) = (line.strip_prefix('+'), &file) {
            out.push(Added {
                file: f.clone(),
                line: next,
                text: text.to_owned(),
            });
            next = next.saturating_add(1);
        } else if line.starts_with(' ') {
            next = next.saturating_add(1);
        }
    }
    out
}

/// What the pass decided, from its final message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// The history reads well.
    Pass,
    /// It does not: the reasons, as the pass wrote them.
    SendBack(String),
}

/// The pass's verdict from its `Verdict:` line; `None` when it gave none
/// (missing evidence is not a pass).
#[must_use]
pub fn verdict(text: &str) -> Option<Verdict> {
    let line = text.lines().find_map(|l| {
        let l = l.trim().trim_start_matches(['*', '`']).trim_start();
        l.get(..8)
            .filter(|p| p.eq_ignore_ascii_case("verdict:"))
            .and_then(|_| l.get(8..))
    })?;
    let word = line
        .trim()
        .trim_matches(['*', '`'])
        .trim()
        .to_ascii_lowercase();
    match word.as_str() {
        "pass" => Some(Verdict::Pass),
        "send back" | "send-back" => Some(Verdict::SendBack(text.trim().to_owned())),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn commit(message: &str, added: &[(&str, &str)]) -> Commit {
        Commit {
            sha: "0123456789abcdef0123456789abcdef01234567".into(),
            message: message.into(),
            added: (1..)
                .zip(added)
                .map(|(line, (file, text))| Added {
                    file: (*file).to_owned(),
                    line,
                    text: (*text).to_owned(),
                })
                .collect(),
        }
    }

    fn rules(c: &Commit, deny: &[String]) -> Vec<Rule> {
        check(std::slice::from_ref(c), deny)
            .into_iter()
            .map(|p| p.rule)
            .collect()
    }

    const GOOD: &str = "fix(land): refuse a push that is not a fast-forward\n\nA push that rewrote the target would drop other people's work.\n";

    #[test]
    fn a_clean_commit_passes_every_check() {
        let c = commit(GOOD, &[("src/a.rs", "let x = 1;")]);
        assert_eq!(rules(&c, &["Acme".into()]), [] as [Rule; 0]);
    }

    #[test]
    fn a_subject_must_be_a_conventional_commit() {
        for bad in [
            "Fix the thing",
            "fix: Capitalised subject",
            "fix: ends with a period.",
            &format!("fix: {}", "a".repeat(70)),
        ] {
            let c = commit(bad, &[]);
            assert_eq!(rules(&c, &[]), [Rule::Subject], "{bad}");
        }
        let p = check(&[commit("Fix the thing", &[])], &[]);
        assert_eq!(
            p.first().map(ToString::to_string).as_deref(),
            Some(
                "0123456789ab message line 1: not a Conventional Commit subject of at most 72 characters: Fix the thing"
            )
        );
    }

    #[test]
    fn attribution_in_the_message_is_refused_but_not_in_code() {
        for line in [
            "Co-Authored-By: Someone <a@b.c>",
            "Generated with an assistant",
            "\u{1f916} made this",
            "https://claude.ai/code/session_01",
            "Claude-Session: x",
        ] {
            let c = commit(&format!("{GOOD}\n{line}\n"), &[]);
            assert_eq!(rules(&c, &[]), [Rule::Attribution], "{line}");
        }
        // The rule's own wording in a file is not a commit's attribution.
        let c = commit(GOOD, &[("rules.md", "- no Co-Authored-By trailer")]);
        assert_eq!(rules(&c, &[]), [] as [Rule; 0]);
    }

    #[test]
    fn deny_listed_names_are_refused_in_messages_and_added_lines() {
        let deny = vec!["Acme".to_owned(), "  ".to_owned()];
        let c = commit(
            "feat: add the acme export\n",
            &[("src/x.rs", "// for ACME only")],
        );
        let p = check(std::slice::from_ref(&c), &deny);
        assert_eq!(
            p.iter().map(|p| p.place.to_string()).collect::<Vec<_>>(),
            ["message line 1", "src/x.rs:1"]
        );
        assert!(p.iter().all(|p| p.rule == Rule::Name("Acme".into())));
        // An empty list, or blank names, refuse nothing.
        assert_eq!(rules(&c, &[]), [] as [Rule; 0]);
        assert_eq!(rules(&c, &[String::new()]), [] as [Rule; 0]);
    }

    #[test]
    fn secrets_are_refused_and_never_quoted() {
        let gh = format!("token = \"ghp_{}\"", "a1".repeat(18));
        let key = [DASHES, "BEGIN OPENSSH PRIVATE ", "KEY", DASHES].concat();
        let aws = ["AKIA", "ABCDEFGHIJKLMNOP"].concat();
        let anthropic = format!("KEY=sk-ant-{}", "x".repeat(24));
        let c = commit(
            GOOD,
            &[("a", &gh), ("b", &key), ("c", &aws), ("d", &anthropic)],
        );
        let p = check(std::slice::from_ref(&c), &[]);
        assert_eq!(
            p.iter().map(|p| p.rule.clone()).collect::<Vec<_>>(),
            [
                Rule::Secret("GitHub token"),
                Rule::Secret("private key"),
                Rule::Secret("AWS key"),
                Rule::Secret("Anthropic key")
            ]
        );
        assert!(p.iter().all(|p| p.line.is_empty()), "{p:?}");
        assert!(!p.iter().any(|p| p.to_string().contains("a1a1")));
    }

    #[test]
    fn near_secrets_are_not_secrets() {
        let public = [DASHES, "BEGIN PUBLIC KEY", DASHES].concat();
        for line in [
            "ghp_short",
            "a ghp_ prefix in prose",
            "xAKIAABCDEFGHIJKLMNOP",
            "AKIAABCDEFGHIJKLMNOPQ",
            "AKIAabcdefghijklmnop",
            public.as_str(),
        ] {
            assert_eq!(secret_kind(line), None, "{line}");
        }
    }

    #[test]
    fn landings_own_sources_pass_the_secret_check() {
        // kitchn's history goes through kitchn land too: the detector and
        // its fixtures must not look like the secrets they catch.
        for (name, text) in [
            ("land_checks.rs", include_str!("land_checks.rs")),
            ("land.rs", include_str!("land.rs")),
        ] {
            for (n, line) in text.lines().enumerate() {
                assert_eq!(secret_kind(line), None, "{name}:{}", n.saturating_add(1));
            }
        }
    }

    #[test]
    fn bodies_that_tell_the_review_story_are_refused() {
        for line in [
            "Fixes the inspection finding about the lock.",
            "Second round of fixes.",
            "Changed in round 2.",
            "As requested by the reviewer.",
            "Split as ordered by the sous-chef.",
            "Split as ordered by\nthe sous-chef.",
            "The guard moves out, as the review asked.",
            "As the inspection requested, the lock is held.",
            "Reworded as the pass asked.",
            "Addressed the feedback on naming.",
            "Addressed feedback.",
            "Renamed per review.",
            "Fixes both review findings.",
        ] {
            let c = commit(&format!("fix: keep the lock short\n\n{line}\n"), &[]);
            assert!(
                matches!(rules(&c, &[]).as_slice(), [Rule::Process(_)]),
                "{line}"
            );
        }
        // The subject is checked as a subject only, and these are not the words.
        for line in [
            "A round-trip through JSON keeps the order of keys.",
            "Rounding stays as it was.",
            "Rounds the timestamp down to the second.",
            "Finding the file takes one stat.",
        ] {
            let c = commit(&format!("fix: keep the lock short\n\n{line}\n"), &[]);
            assert!(rules(&c, &[]).is_empty(), "{line}");
        }
    }

    #[test]
    fn bodies_that_name_kitchns_roles_pass() {
        for line in [
            "The sous-chef now names its own pane from its start hook.",
            "Both sous-chefs read the outbox, so neither loses a line.",
            "An inspection starts from the board once the cook reports.",
            "The order from the board reaches the cook's pane once.",
            // The review desk is a feature: its words are product words.
            "kitchn's brief gave every project the same reviewer",
            "Each reviewer reads the pull request once.",
            "Reviews of a stacked branch name their base.",
            "A review is posted only after the owner's yes.",
            // Who asked is not a review of the branch, or nobody is named.
            "Answering a dialog marks the task as ordered.",
            "It lists the tabs as requested by the caller.",
            "A lane shows its cooks as ordered.\n\nThe pass reads them later.",
        ] {
            let c = commit(&format!("fix(souschef): keep the pane\n\n{line}\n"), &[]);
            assert!(rules(&c, &[]).is_empty(), "{line}");
        }
    }

    #[test]
    fn diff_lines_keep_their_file_and_new_line_number() {
        let diff = "\
diff --git a/src/a.rs b/src/a.rs
index 1..2 100644
--- a/src/a.rs
+++ b/src/a.rs
@@ -3,0 +4,2 @@ fn x() {
+one
+++ two
@@ -9 +11 @@
-old
+three
diff --git a/gone.rs b/gone.rs
--- a/gone.rs
+++ /dev/null
@@ -1 +0,0 @@
-bye
";
        let added = parse_diff(diff);
        assert_eq!(
            added
                .iter()
                .map(|a| (a.file.as_str(), a.line, a.text.as_str()))
                .collect::<Vec<_>>(),
            [
                ("src/a.rs", 4, "one"),
                ("src/a.rs", 5, "++ two"),
                ("src/a.rs", 11, "three")
            ]
        );
        assert_eq!(parse_diff(""), [] as [Added; 0]);
    }

    #[test]
    fn the_verdict_line_decides_and_no_line_is_no_verdict() {
        assert_eq!(verdict("Verdict: pass\nReasons:\n"), Some(Verdict::Pass));
        assert_eq!(verdict("**Verdict:** PASS"), Some(Verdict::Pass));
        let back = "Verdict: send back\nReasons:\n- abc: two changes";
        assert_eq!(verdict(back), Some(Verdict::SendBack(back.into())));
        assert_eq!(verdict("Looks fine to me."), None);
        assert_eq!(verdict("Verdict: pass | send back"), None);
        assert_eq!(verdict(""), None);
    }
}
