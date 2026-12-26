//! A cook's stage (cooking → inspecting → revise/fixing → ready → PR), and
//! what the board's detail pane knows of one task: its report, questions,
//! activity, what it runs, its pull request, and its branch's commits.

use std::fs;

use kitchn_core::{
    Activity, Home, Rex, RexCli, Role, TaskMeta, TaskState, output_path, recent_activity,
};
use ratatui::style::Color;

/// Where a cook is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// Writing code.
    Cooking,
    /// A fix round is running.
    Fixing,
    /// Waiting on an answer.
    Question,
    /// Finished, not inspected yet.
    ToInspect,
    /// An inspection is running.
    Inspecting,
    /// The inspection asks for changes.
    Revise,
    /// The inspection found it sound: ready for a pull request.
    Ready,
    /// A pull request is open.
    InReview,
    /// It failed.
    Failed,
    /// Finished, and its record settles it: marked done, its pane closed
    /// or released, whatever its last inspection said.
    Done,
}

impl Stage {
    /// Short label for the board's STAGE column.
    #[must_use]
    pub fn label(self, fix_round: u32, pr: Option<u64>) -> String {
        match self {
            Self::Cooking => "cooking".into(),
            Self::Fixing if fix_round > 0 => format!("fixing (round {fix_round})"),
            Self::Fixing => "fixing".into(),
            Self::Question => "question".into(),
            Self::ToInspect => "to inspect".into(),
            Self::Inspecting => "inspecting".into(),
            Self::Revise => "revise".into(),
            Self::Ready => "ready for PR".into(),
            Self::InReview => pr.map_or_else(|| "in review".into(), |n| format!("PR #{n}")),
            Self::Failed => "failed".into(),
            Self::Done => "done".into(),
        }
    }

    /// Its color.
    #[must_use]
    pub const fn color(self) -> Color {
        match self {
            Self::Cooking | Self::Fixing | Self::Inspecting | Self::ToInspect | Self::Revise => {
                crate::palette::BUSY
            }
            Self::Question => crate::palette::ASK,
            Self::Ready | Self::InReview | Self::Done => crate::palette::GOOD,
            Self::Failed => crate::palette::BAD,
        }
    }
}

/// `text` on one line (whitespace folded), cut to `max` characters with "…".
#[must_use]
pub fn clip(text: &str, max: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        return flat;
    }
    let mut cut: String = flat.chars().take(max.saturating_sub(1)).collect();
    cut.truncate(cut.trim_end().len());
    cut.push('…');
    cut
}

/// A ping without the "i100: " or "#111: " its cook put in front.
#[must_use]
pub fn without_tag(text: &str) -> &str {
    match text.split_once(": ") {
        Some((tag, rest))
            if !tag.is_empty()
                && !tag.contains(' ')
                && tag
                    .trim_start_matches(['i', '#'])
                    .chars()
                    .all(|c| c.is_ascii_digit())
                && tag.chars().any(|c| c.is_ascii_digit()) =>
        {
            rest
        }
        _ => text,
    }
}

/// A shell command without its set-up: `cd …`, `S=…` assignments and
/// `source …` steps dropped, so what it runs shows.
#[must_use]
pub fn plain_command(command: &str) -> String {
    let steps: Vec<&str> = command
        .split([';', '\n'])
        .flat_map(|s| s.split("&&"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let is_setup = |s: &str| {
        s.starts_with("cd ")
            || s.starts_with("source ")
            || s.starts_with("export ")
            || (s.split_once('=').is_some_and(|(k, v)| {
                !k.is_empty()
                    && k.chars()
                        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
                    && !v.contains(' ')
            }))
    };
    let kept: Vec<&str> = steps.iter().copied().filter(|s| !is_setup(s)).collect();
    if kept.is_empty() {
        steps.join("; ")
    } else {
        kept.join("; ")
    }
}

/// How many subagents an agent has at work, as the detail pane says it
/// ("2 helpers"), and their kinds; `None` when it has none.
#[must_use]
pub fn helpers_line(helpers: &[crate::hook::Helper]) -> Option<(String, String)> {
    let n = helpers.len();
    if n == 0 {
        return None;
    }
    let count = if n == 1 {
        "1 helper".to_owned()
    } else {
        format!("{n} helpers")
    };
    let mut kinds: Vec<&str> = helpers
        .iter()
        .map(|h| h.kind.as_str())
        .filter(|k| !k.is_empty())
        .collect();
    kinds.sort_unstable();
    kinds.dedup();
    Some((count, kinds.join(", ")))
}

/// A cook's stage from its state, its latest inspection's verdict (or
/// state), its fix round and its pull request.
#[must_use]
pub fn stage(state: &TaskState, inspection: &str, fix_round: u32, pr: Option<u64>) -> Stage {
    let verdict = inspection.split_whitespace().next().unwrap_or_default();
    match state {
        TaskState::Blocked(k) if k == "question" => Stage::Question,
        TaskState::Failed => Stage::Failed,
        TaskState::Working if fix_round > 0 => Stage::Fixing,
        // Working again after an inspection: on its findings, in its own tab.
        TaskState::Working if verdict == "working" => Stage::Inspecting,
        TaskState::Working if !verdict.is_empty() => Stage::Fixing,
        TaskState::Working | TaskState::Blocked(_) | TaskState::Starting => Stage::Cooking,
        TaskState::Done if pr.is_some() => Stage::InReview,
        TaskState::Done => match verdict {
            "" => Stage::ToInspect,
            "working" => Stage::Inspecting,
            "sound" => Stage::Ready,
            _ => Stage::Revise,
        },
    }
}

/// A report's gist: what the board shows instead of the whole file.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ReportSummary {
    /// `Outcome:` (done, blocked, failed…).
    pub outcome: Option<String>,
    /// `Head:`, short.
    pub head: Option<String>,
    /// The first lines of prose, at most two.
    pub gist: Vec<String>,
    /// How many lines the report has.
    pub lines: usize,
}

impl ReportSummary {
    /// Reads the fields a report starts with and its first prose.
    #[must_use]
    pub fn parse(text: &str) -> Self {
        let mut s = Self {
            outcome: kitchn_core::outcome_said(text).map(str::to_lowercase),
            lines: text.lines().filter(|l| !l.trim().is_empty()).count(),
            ..Self::default()
        };
        for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
            let field = |name: &str| {
                line.strip_prefix(name)
                    .and_then(|r| r.strip_prefix(':'))
                    .map(|v| v.trim().trim_matches('*').trim().to_owned())
            };
            if kitchn_core::outcome_line(line).is_some() {
                continue;
            }
            if let Some(v) = field("Head").or_else(|| field("**Head")) {
                s.head = Some(v.chars().take(8).collect());
            } else if s.gist.len() < 2 && !line.starts_with('#') && !line.starts_with("---") {
                let prose = line.trim_start_matches(['-', '*', ' ']);
                s.gist.push(prose.chars().take(220).collect());
            }
        }
        s
    }

    /// The outcome's colour.
    #[must_use]
    pub fn color(&self) -> Color {
        match self
            .outcome
            .as_deref()
            .map(|o| o.split_whitespace().next().unwrap_or_default())
        {
            Some("done" | "ready") => crate::palette::GOOD,
            Some("blocked" | "partial") => crate::palette::ASK,
            Some("failed") => crate::palette::BAD,
            _ => crate::palette::TEXT,
        }
    }
}

/// Everything the detail pane shows of one task, read off the UI thread.
pub struct Detail {
    pub meta: TaskMeta,
    pub state: TaskState,
    pub report: Option<ReportSummary>,
    pub feed: Vec<Activity>,
    /// Whether its tab is open.
    pub tab_open: bool,
    /// Whether its agent is in the middle of a turn (from its tab's footer).
    pub mid_turn: bool,
    /// Commands the agent launched that have not ended (from its hooks).
    pub runs: Vec<crate::hook::OpenRun>,
    /// Its agent's subagents at work (from its hooks).
    pub helpers: Vec<crate::hook::Helper>,
    /// Its processes using CPU now (the agent itself left out).
    pub busy: Vec<crate::procs::Proc>,
    /// Its pull request, as the heartbeat last saved it.
    pub pr: Option<crate::ci::PrInfo>,
    /// A cook's commits past its base, newest first: (short hash, subject).
    pub commits: Vec<(String, String)>,
    /// Their size: lines added, lines removed, files changed. None when
    /// git could not read the branch.
    pub diff: Option<(u64, u64, usize)>,
    /// Where its time went (`build 41m · test 52m · think 18m`), when its
    /// hooks logged any.
    pub time: Option<String>,
}

impl Detail {
    /// Reads `meta`'s details now.
    pub fn read(home: &Home, rex: &RexCli, meta: TaskMeta, state: TaskState) -> Self {
        let report = fs::read_to_string(output_path(home, &meta))
            .ok()
            .filter(|t| !t.trim().is_empty())
            .map(|t| ReportSummary::parse(&t));
        // Only the tab's footer is read: Rex shows the screen itself.
        let tail = meta
            .block
            .as_ref()
            .and_then(|b| rex.screen_tail(b, 6).ok().flatten());
        let tab_open = tail.is_some();
        let mid_turn = tail.is_some_and(|t| t.contains("esc to interrupt"));
        let busy = crate::procs::of_task(&meta)
            .unwrap_or_default()
            .into_iter()
            .filter(|p| !p.is_agent() && p.cpu >= 5.0)
            .collect();
        let work = (meta.role == Role::Cook)
            .then(|| crate::push::branch_work(&meta))
            .flatten();
        let diff = work.as_ref().map(crate::push::BranchWork::size);
        let entries = kitchn_core::read_runs(home).map_or_default(|ledger| ledger.entries);
        let time = crate::time_use::of_task(home, &meta, &entries, crate::time_use::now_millis())
            .and_then(|t| crate::time_use::line(&t.totals));
        Self {
            time,
            commits: work.map_or_default(|w| w.commits),
            diff,
            pr: crate::ci::saved(home, &meta),
            runs: crate::hook::task_runs(home, &meta.id),
            helpers: crate::hook::task_helpers(home, &meta.id),
            busy,
            feed: recent_activity(home, &meta.id, 40),
            meta,
            state,
            report,
            tab_open,
            mid_turn,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_lose_their_set_up() {
        assert_eq!(
            plain_command("cd /w/i89; S=/tmp/s; FSTP_OPS=pay timeout 1600 cargo test -p x"),
            "FSTP_OPS=pay timeout 1600 cargo test -p x"
        );
        assert_eq!(
            plain_command("cd /w && source env.sh && make test"),
            "make test"
        );
        assert_eq!(plain_command("cd /w"), "cd /w");
        assert_eq!(plain_command(""), "");
    }

    fn helper(id: &str, kind: &str) -> crate::hook::Helper {
        crate::hook::Helper {
            id: id.into(),
            kind: kind.into(),
            started_at: "2026-12-21T10:00:00.000Z".into(),
        }
    }

    #[test]
    fn helpers_are_counted_with_their_kinds() {
        assert_eq!(
            helpers_line(&[
                helper("a1", "general-purpose"),
                helper("a2", "Explore"),
                helper("a3", "Explore")
            ]),
            Some(("3 helpers".into(), "Explore, general-purpose".into()))
        );
        assert_eq!(
            helpers_line(&[helper("a1", "")]),
            Some(("1 helper".into(), String::new()))
        );
        assert_eq!(helpers_line(&[]), None);
    }

    #[test]
    fn clip_folds_and_cuts() {
        assert_eq!(clip("a  b\n c", 10), "a b c");
        assert_eq!(clip("abcdef ghij", 8), "abcdef…");
        assert_eq!(clip("", 5), "");
    }

    #[test]
    fn a_report_is_summed_up() {
        let r = ReportSummary::parse(
            "# Report\n\nOutcome: done\nHead: d86db9afb29fb6f0\n\nDecision (David): remove the committee step.\n- Acceptance is the finance approver's.\n- third\n",
        );
        assert_eq!(r.outcome.as_deref(), Some("done"));
        assert_eq!(r.head.as_deref(), Some("d86db9af"));
        assert_eq!(
            r.gist,
            [
                "Decision (David): remove the committee step.",
                "Acceptance is the finance approver's."
            ]
        );
        assert_eq!(r.lines, 6);
        assert_eq!(r.color(), Color::Green);
    }

    #[test]
    fn bold_fields_and_odd_reports_still_parse() {
        let r = ReportSummary::parse("**Outcome:** Blocked\n");
        assert_eq!(r.outcome.as_deref(), Some("blocked"));
        assert_eq!(r.color(), Color::Magenta);
        let r = ReportSummary::parse("Outcome: blocked\nNo access.\n\n## Later\nOutcome: done\n");
        assert_eq!(r.outcome.as_deref(), Some("done"), "the last one counts");
        assert_eq!(r.gist, ["No access."]);
        assert_eq!(ReportSummary::parse(""), ReportSummary::default());
        assert_eq!(ReportSummary::parse("just prose").gist, ["just prose"]);
    }

    #[test]
    fn stages_follow_the_cooks_life() {
        let done = TaskState::Done;
        assert_eq!(stage(&TaskState::Working, "", 0, None), Stage::Cooking);
        assert_eq!(stage(&TaskState::Working, "revise", 2, None), Stage::Fixing);
        assert_eq!(
            stage(&TaskState::Working, "revise (2)", 0, None),
            Stage::Fixing
        );
        assert_eq!(
            stage(&TaskState::Working, "working", 0, None),
            Stage::Inspecting
        );
        assert_eq!(stage(&done, "", 0, None), Stage::ToInspect);
        assert_eq!(stage(&done, "working", 0, None), Stage::Inspecting);
        assert_eq!(stage(&done, "revise (2)", 1, None), Stage::Revise);
        assert_eq!(stage(&done, "sound", 1, None), Stage::Ready);
        assert_eq!(stage(&done, "sound", 1, Some(113)), Stage::InReview);
    }

    #[test]
    fn blocked_and_failed_stand_out() {
        assert_eq!(
            stage(&TaskState::Blocked("question".into()), "", 0, None),
            Stage::Question
        );
        assert_eq!(
            stage(&TaskState::Blocked("other".into()), "", 0, None),
            Stage::Cooking
        );
        assert_eq!(stage(&TaskState::Failed, "sound", 0, None), Stage::Failed);
    }

    #[test]
    fn labels_name_the_round_and_pr() {
        assert_eq!(Stage::Fixing.label(2, None), "fixing (round 2)");
        assert_eq!(Stage::Fixing.label(0, None), "fixing");
        assert_eq!(Stage::InReview.label(0, Some(113)), "PR #113");
        assert_eq!(Stage::InReview.label(0, None), "in review");
    }
}
