//! A headless run's end, told to its project's sous-chef: one line when a
//! research, a review or an inspection finishes or fails, through the
//! outbox, under a key of its own run so it is told once.

use std::path::Path;

use kitchn_core::{Role, TaskMeta};

use crate::outbox::{Key, Sender, Source};

/// The longest title in a line, in characters.
const TITLE_CHARS: usize = 120;

/// The longest failure reason, in characters.
const REASON_CHARS: usize = 200;

/// How a headless run ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome<'a> {
    /// It wrote its result.
    Done {
        /// Where.
        out: &'a Path,
        /// A review's or an inspection's verdict.
        verdict: Option<&'static str>,
    },
    /// It failed, and why.
    Failed(String),
}

/// Why a run failed: its exit code and the last line it printed, or that it
/// wrote no result.
#[must_use]
pub fn reason(code: i32, log: &str) -> String {
    let last = log
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(|l| crate::board_detail::clip(&kitchn_core::redact(l), REASON_CHARS));
    match (code, last) {
        (0, _) => "it wrote no result".to_owned(),
        (code, Some(line)) => format!("exit {code}: {line}"),
        (code, None) => format!("exit {code}"),
    }
}

/// What the run worked on, and the word for its kind.
fn what(meta: &TaskMeta) -> (&'static str, String) {
    let title = |t: String| crate::board_detail::clip(&t, TITLE_CHARS);
    match meta.role {
        Role::Commis => (
            "research",
            title(
                meta.extra_str("question")
                    .unwrap_or_else(|| meta.id.to_string()),
            ),
        ),
        Role::Expediter => (
            "review",
            meta.pr
                .map_or_else(|| meta.id.to_string(), |pr| format!("{}#{pr}", meta.repo)),
        ),
        Role::Inspector => (
            "inspection",
            meta.subject
                .as_ref()
                .map_or_else(|| meta.id.to_string(), |s| format!("of {s}")),
        ),
        Role::Cook | Role::Gardener | Role::Drafter => ("run", meta.id.to_string()),
    }
}

/// The line for the sous-chef.
#[must_use]
pub fn line(meta: &TaskMeta, outcome: &Outcome<'_>) -> String {
    let (kind, title) = what(meta);
    let id = &meta.id;
    match outcome {
        Outcome::Done {
            out,
            verdict: Some(v),
        } => format!(
            "kitchn: {kind} done ({v}): {title} ({id}) — {}",
            out.display()
        ),
        Outcome::Done { out, verdict: None } => {
            format!("kitchn: {kind} done: {title} ({id}) — {}", out.display())
        }
        Outcome::Failed(why) => format!("kitchn: {kind} failed: {title} ({id}): {why}"),
    }
}

/// What names `run`: its run id, else its exit file.
fn run_name(run: &crate::headless::Run) -> String {
    run.id
        .as_ref()
        .map_or_else(|| run.exit_file.display().to_string(), ToString::to_string)
}

/// The key `run` ends under: one per run. A failure's key is checked again
/// when it is typed, so a task marked done meanwhile is told no failure.
///
/// # Errors
/// Never in practice: the key is hex digits.
pub fn key(
    run: &crate::headless::Run,
    meta: &TaskMeta,
    outcome: &Outcome<'_>,
) -> anyhow::Result<Key> {
    match outcome {
        Outcome::Done { .. } => Key::once(&run_name(run)),
        Outcome::Failed(_) => Key::run_failed(&meta.id, &run_name(run)),
    }
}

/// Tells `meta`'s sous-chef how `run` ended. Best effort: a run's end is
/// never failed by its notice, which says why it was not told instead.
pub fn tell(run: &crate::headless::Run, meta: &TaskMeta, outcome: &Outcome<'_>) {
    let text = line(meta, outcome);
    let told = key(run, meta, outcome)
        .and_then(|k| crate::sous::tell_once(&meta.root, &k, &Sender::Kitchn(Source::Run), &text));
    if let Err(e) = told {
        eprintln!("kitchn: the sous-chef was not told this run ended: {e:#}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta(role: &str, extra: &serde_json::Value) -> TaskMeta {
        let mut v = serde_json::json!({
            "id": "acme-research-cache", "role": role, "repo": "acme/app", "root": "/r",
            "agent": "codex",
        });
        if let (Some(m), Some(e)) = (v.as_object_mut(), extra.as_object()) {
            m.extend(e.clone());
        }
        serde_json::from_value(v).unwrap_or_else(|e| unreachable!("{e}"))
    }

    #[test]
    fn a_finished_research_names_its_question_and_result() {
        let m = meta(
            "commis",
            &serde_json::json!({"question": "Where does the cache\nget invalidated?"}),
        );
        let out = Path::new("/h/tasks/acme-research-cache/research.md");
        assert_eq!(
            line(&m, &Outcome::Done { out, verdict: None }),
            "kitchn: research done: Where does the cache get invalidated? (acme-research-cache) — /h/tasks/acme-research-cache/research.md"
        );
    }

    #[test]
    fn reviews_and_inspections_carry_their_verdict() {
        let review = meta(
            "expediter",
            &serde_json::json!({"id": "acme-pr-7", "pr": 7}),
        );
        let out = Path::new("/o");
        assert_eq!(
            line(
                &review,
                &Outcome::Done {
                    out,
                    verdict: Some("approve")
                }
            ),
            "kitchn: review done (approve): acme/app#7 (acme-pr-7) — /o"
        );
        let insp = meta(
            "inspector",
            &serde_json::json!({"id": "acme-1-inspect-2", "subject": "acme-1"}),
        );
        assert_eq!(
            line(
                &insp,
                &Outcome::Failed(reason(3, "starting\nerror: out of credits\n\n"))
            ),
            "kitchn: inspection failed: of acme-1 (acme-1-inspect-2): exit 3: error: out of credits"
        );
    }

    #[test]
    fn a_failure_says_why_without_secrets() {
        assert_eq!(reason(0, "all good"), "it wrote no result");
        assert_eq!(reason(1, ""), "exit 1");
        let token = crate::util::fake_github_token();
        let why = reason(2, &format!("auth {token} refused"));
        assert!(why.starts_with("exit 2: auth "), "{why}");
        assert!(!why.contains(&token), "{why}");
        assert!(reason(2, &"x".repeat(500)).chars().count() <= REASON_CHARS + 8);
    }

    fn run(id: Option<&str>, exit: &str) -> crate::headless::Run {
        crate::headless::Run {
            agent: kitchn_core::Agent::Codex,
            id: id.map(|i| i.parse().unwrap_or_else(|e| unreachable!("{e}"))),
            worktree: "/w".into(),
            out: "/o".into(),
            prompt: "p".into(),
            exit_file: exit.into(),
            bin: "codex".into(),
            label: "l".into(),
            subagent_cap: kitchn_core::DEFAULT_SUBAGENT_CAP,
            budget: None,
            extra: Vec::new(),
        }
    }

    #[test]
    fn a_run_ends_under_one_key_and_is_queued_once() {
        let m = meta("commis", &serde_json::json!({}));
        let done = Outcome::Done {
            out: Path::new("/o"),
            verdict: None,
        };
        let failed = Outcome::Failed("exit 1".into());
        let key = |r: &crate::headless::Run| key(r, &m, &done).ok();
        let a = key(&run(Some("acme-research-cache#1"), "/t/exit.code"));
        let again = key(&run(Some("acme-research-cache#1"), "/other"));
        let retry = key(&run(Some("acme-research-cache#2"), "/t/exit.code"));
        let unnoted = key(&run(None, "/t/exit.code"));
        assert!(a.is_some());
        assert_eq!(a, again, "the same run, the same key");
        assert_ne!(a, retry, "a retry is told on its own");
        assert_ne!(a, unnoted);
        // A failure goes under its task's run-failed key, checked when typed.
        let fail = super::key(&run(Some("acme-research-cache#1"), "/t"), &m, &failed).ok();
        assert_eq!(
            fail.as_ref().map(ToString::to_string).as_deref(),
            Some("run-failed.acme-research-cache@2643cdedd15d7f60")
        );
        assert!(fail.is_some_and(|k| k.checked_when_typed()));
        // Queued twice (a notice retried), the outbox holds it once.
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = kitchn_core::Home::new(tmp.path());
        let sous = crate::sous::Sous::new(&home, "acme");
        let k = a.unwrap_or_else(|| unreachable!());
        let from = Sender::Kitchn(Source::Run);
        for _ in 0..2 {
            crate::outbox::queue(&home, &sous, &k, &from, "kitchn: research done: x")
                .unwrap_or_else(|e| unreachable!("{e:#}"));
        }
        assert!(crate::outbox::waiting(&sous, &k));
        let queued = std::fs::read_dir(sous.dir().join("outbox")).map_or(0, Iterator::count);
        assert_eq!(queued, 1);
    }
}
