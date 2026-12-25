//! `kitchn stats models`: how each role did with each model, from the
//! house's run ledger: runs, inspections of their work and how many passed,
//! inspection rounds until a task passed, findings raised against their
//! work by severity, and the tokens agents reported. An inspection counts
//! for the run it inspected (a fix round's own run, not the task's first).
//! Nothing is estimated: a run whose agent reported no tokens adds none,
//! and a row with no reported tokens shows "—".

use std::collections::BTreeMap;

use anyhow::Result;
use kitchn_core::{
    Agent, Findings, Home, RunEnded, RunEntry, RunId, RunLedger, RunRole, RunStarted, TaskId, Usage,
};
use serde::Serialize;

use crate::human::{Cell, Look, Table};

/// What is shown where nothing is known.
const NONE: &str = "—";

/// One role on one agent and model.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelStats {
    /// Who the runs worked as.
    pub role: RunRole,
    /// The agent that ran them.
    pub agent: Agent,
    /// The model passed; `None`: the agent's own default.
    pub model: Option<String>,
    /// How many runs.
    pub runs: u32,
    /// How many inspections their work had.
    pub inspections: u32,
    /// How many of those passed it.
    pub passed: u32,
    /// For the tasks whose passing inspection was of one of these runs: the
    /// task's inspections up to that pass, averaged.
    pub rounds_to_pass: Option<f64>,
    /// Findings inspections raised against their work.
    pub findings: Findings,
    /// How many runs reported their tokens.
    pub runs_with_usage: u32,
    /// The tokens those runs reported, added up; `None` when none did.
    pub usage: Option<Usage>,
}

/// What `kitchn stats models --json` prints.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    /// One row per role, agent and model.
    pub rows: Vec<ModelStats>,
    /// Ledger lines that did not read, left out of the rows.
    pub unreadable_lines: usize,
}

/// A run: its start and, for a headless run, its end.
struct Run<'a> {
    started: &'a RunStarted,
    ended: Option<&'a RunEnded>,
}

impl Run<'_> {
    /// Its row: the end's agent and model, when Claude ran a run launched
    /// on Codex.
    fn key(&self) -> Key {
        let s = self.started;
        let (agent, model) = self.ended.map_or((s.agent, s.model.as_deref()), |e| {
            (e.agent, e.model.as_deref())
        });
        Key {
            role: s.role,
            agent: agent.as_str(),
            model: model.map(str::to_owned),
        }
    }
}

/// What rows are grouped by, in the order they are listed.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Key {
    role: RunRole,
    agent: &'static str,
    model: Option<String>,
}

/// The ledger's runs in the order they started, each with its end, paired
/// by run id whichever line came first. An end with no start is left out.
fn runs(entries: &[RunEntry]) -> Vec<Run<'_>> {
    let ends: BTreeMap<&RunId, &RunEnded> = entries
        .iter()
        .filter_map(|e| match e {
            RunEntry::Ended(e) => Some((&e.run, e)),
            RunEntry::Started(_) | RunEntry::Failed(_) => None,
        })
        .collect();
    entries
        .iter()
        .filter_map(|e| match e {
            RunEntry::Started(s) => Some(Run {
                started: s,
                ended: ends.get(&s.run).copied(),
            }),
            RunEntry::Ended(_) | RunEntry::Failed(_) => None,
        })
        .collect()
}

/// Mutable totals of one row.
#[derive(Default)]
struct Totals {
    runs: u32,
    inspections: u32,
    passed: u32,
    tasks_passed: u32,
    rounds: u32,
    findings: Findings,
    runs_with_usage: u32,
    usage: Option<Usage>,
}

/// The rows of `kitchn stats models` from the ledger's entries, by role,
/// agent and model.
#[must_use]
pub fn compute(entries: &[RunEntry]) -> Vec<ModelStats> {
    let runs = runs(entries);
    let mut rows: BTreeMap<Key, Totals> = BTreeMap::new();
    let mut keys: BTreeMap<&RunId, Key> = BTreeMap::new();
    for run in &runs {
        let key = run.key();
        keys.insert(&run.started.run, key.clone());
        let t = rows.entry(key).or_default();
        t.runs = t.runs.saturating_add(1);
        if let Some(u) = run.ended.and_then(|e| e.usage) {
            t.runs_with_usage = t.runs_with_usage.saturating_add(1);
            t.usage = Some(t.usage.map_or(u, |sum| sum.plus(u)));
        }
    }
    // Each finished inspection, in the order it started, for the run it
    // inspected; and how many of its task's inspections came before.
    let mut rounds: BTreeMap<&TaskId, u32> = BTreeMap::new();
    let mut passed: BTreeMap<&TaskId, bool> = BTreeMap::new();
    for run in &runs {
        let (Some(inspected), Some(end)) = (&run.started.inspects, run.ended) else {
            continue;
        };
        let Some(verdict) = end.verdict else {
            continue;
        };
        let task = inspected.task();
        let round = rounds.entry(task).or_default();
        *round = round.saturating_add(1);
        let round = *round;
        let Some(t) = keys.get(inspected).and_then(|k| rows.get_mut(k)) else {
            continue;
        };
        t.inspections = t.inspections.saturating_add(1);
        if let Some(f) = end.findings {
            t.findings = t.findings.plus(f);
        }
        if verdict.passes() {
            t.passed = t.passed.saturating_add(1);
            let first_pass = passed.insert(task, true).is_none();
            if first_pass {
                t.tasks_passed = t.tasks_passed.saturating_add(1);
                t.rounds = t.rounds.saturating_add(round);
            }
        }
    }
    rows.into_iter()
        .filter_map(|(k, t)| {
            Some(ModelStats {
                role: k.role,
                agent: k.agent.parse().ok()?,
                model: k.model,
                runs: t.runs,
                inspections: t.inspections,
                passed: t.passed,
                rounds_to_pass: (t.tasks_passed > 0)
                    .then(|| f64::from(t.rounds) / f64::from(t.tasks_passed)),
                findings: t.findings,
                runs_with_usage: t.runs_with_usage,
                usage: t.usage,
            })
        })
        .collect()
}

/// The report of a ledger as read.
#[must_use]
pub fn report(ledger: &RunLedger) -> Report {
    Report {
        rows: compute(&ledger.entries),
        unreadable_lines: ledger.unreadable,
    }
}

/// A token count, short: `950`, `12.3k`, `4.1M`.
fn tokens(n: u64) -> String {
    let tenths = |unit: u64| {
        let t = n.saturating_mul(10) / unit;
        format!("{}.{}", t / 10, t % 10)
    };
    match n {
        0..1_000 => n.to_string(),
        1_000..1_000_000 => format!("{}k", tenths(1_000)),
        _ => format!("{}M", tenths(1_000_000)),
    }
}

/// The tokens column: input (cache included) and output, and how many runs
/// reported them when not all did.
fn usage_cell(s: &ModelStats) -> String {
    let Some(u) = s.usage else {
        return NONE.to_owned();
    };
    let input = u
        .input_tokens
        .saturating_add(u.cache_read_tokens)
        .saturating_add(u.cache_write_tokens);
    let text = format!("{} in · {} out", tokens(input), tokens(u.output_tokens));
    if s.runs_with_usage < s.runs {
        format!("{text} ({} of {} runs)", s.runs_with_usage, s.runs)
    } else {
        text
    }
}

/// The rows as a table, a header first.
#[must_use]
pub fn table(rows: &[ModelStats], look: &Look) -> Vec<String> {
    let mut t = Table::default();
    t.row(
        [
            "ROLE",
            "AGENT",
            "MODEL",
            "RUNS",
            "PASSED",
            "ROUNDS TO PASS",
            "FINDINGS H/M/L",
            "TOKENS",
        ]
        .into_iter()
        .map(Cell::new)
        .collect(),
    );
    for s in rows {
        let (passed, findings) = if s.inspections == 0 {
            (NONE.to_owned(), NONE.to_owned())
        } else {
            let f = s.findings;
            (
                format!("{} of {}", s.passed, s.inspections),
                format!("{}/{}/{}", f.high, f.medium, f.low),
            )
        };
        t.row(vec![
            Cell::new(s.role.as_str()),
            Cell::new(s.agent.as_str()),
            Cell::new(s.model.as_deref().unwrap_or("agent default")),
            Cell::new(s.runs.to_string()).right(),
            Cell::new(passed),
            Cell::new(
                s.rounds_to_pass
                    .map_or_else(|| NONE.to_owned(), |r| format!("{r:.1}")),
            )
            .right(),
            Cell::new(findings),
            Cell::new(usage_cell(s)),
        ]);
    }
    t.lines(look, 0)
}

/// What the ledger's unreadable lines are, said once; `None` when there
/// are none.
#[must_use]
pub fn unreadable_note(n: usize) -> Option<String> {
    match n {
        0 => None,
        1 => Some("1 unreadable line in the run ledger, left out".to_owned()),
        n => Some(format!("{n} unreadable lines in the run ledger, left out")),
    }
}

/// `kitchn stats models`.
///
/// # Errors
/// When kitchn's home or its run ledger cannot be read.
pub fn run_models(json: bool) -> Result<()> {
    let home = Home::from_env()?;
    let report = report(&kitchn_core::read_runs(&home)?);
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else if report.rows.is_empty() && report.unreadable_lines == 0 {
        println!("no runs in the ledger yet: kitchn notes each run it starts from now on");
    } else {
        for line in table(&report.rows, &Look::stdout()) {
            println!("{line}");
        }
    }
    if let Some(note) = unreadable_note(report.unreadable_lines) {
        eprintln!("kitchn: {note}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A ledger in its file's shape: cook tasks on opus (acme-i1 with a fix
    /// round), one on gpt-6-sol, acme-i4 whose fix round moved to Codex and
    /// then passed, their inspections (one Claude ran for Codex), two
    /// reviews (one whose end was written before its start) and a
    /// sous-chef.
    const FIXTURE: &str = include_str!("../tests/fixtures/runs.jsonl");

    fn rows() -> Vec<ModelStats> {
        compute(&kitchn_core::parse_runs(FIXTURE).entries)
    }

    fn row<'a>(
        rows: &'a [ModelStats],
        role: RunRole,
        agent: Agent,
        model: Option<&str>,
    ) -> &'a ModelStats {
        rows.iter()
            .find(|r| r.role == role && r.agent == agent && r.model.as_deref() == model)
            .unwrap_or_else(|| unreachable!("no {role} {agent} {model:?} in {rows:#?}"))
    }

    #[test]
    fn each_inspection_counts_for_the_run_it_inspected() {
        let rows = rows();
        let opus = row(&rows, RunRole::Cook, Agent::Claude, Some("opus"));
        // acme-i1: revise, then sound on its fix round (both opus);
        // acme-i2: sound; acme-i4: revise on opus, then its Codex fix passed.
        assert_eq!(
            (
                opus.runs,
                opus.inspections,
                opus.passed,
                opus.rounds_to_pass
            ),
            (4, 4, 2, Some(1.5)),
            "a fix round is a run of its own"
        );
        assert_eq!(
            opus.findings,
            Findings {
                high: 1,
                medium: 2,
                low: 1
            }
        );
        let sol = row(&rows, RunRole::Cook, Agent::Codex, Some("gpt-6-sol"));
        assert_eq!(
            (sol.runs, sol.inspections, sol.passed, sol.rounds_to_pass),
            (2, 2, 1, Some(2.0)),
            "acme-i4's pass, in its second round, is the Codex fix's"
        );
        assert_eq!(sol.findings.high, 2, "acme-i3's, not acme-i4's first");
        assert_eq!(sol.findings.medium, 0);
    }

    #[test]
    fn a_task_never_passed_has_no_rounds_to_pass() {
        let ledger = concat!(
            r#"{"event":"started","at":"t","run":"a-i1#1","role":"cook","agent":"claude","model":"opus"}"#,
            "\n",
            r#"{"event":"started","at":"t","run":"a-i1-inspect-1#2","role":"inspector","agent":"codex","model":"gpt-6-sol","inspects":"a-i1#1"}"#,
            "\n",
            r#"{"event":"ended","at":"t","run":"a-i1-inspect-1#2","agent":"codex","model":"gpt-6-sol","exit":0,"verdict":"blocked","findings":{"high":0,"medium":0,"low":0}}"#,
            "\n",
            r#"{"event":"started","at":"t","run":"a-i1-inspect-2#3","role":"inspector","agent":"codex","model":"gpt-6-sol","inspects":"a-i1#1"}"#,
            "\n"
        );
        let rows = compute(&kitchn_core::parse_runs(ledger).entries);
        let cook = row(&rows, RunRole::Cook, Agent::Claude, Some("opus"));
        assert_eq!(
            (cook.inspections, cook.passed, cook.rounds_to_pass),
            (1, 0, None),
            "an inspection still running has no verdict yet"
        );
    }

    #[test]
    fn usage_is_what_runs_reported_and_missing_usage_shows_a_dash() {
        let rows = rows();
        let cook = row(&rows, RunRole::Cook, Agent::Claude, Some("opus"));
        assert_eq!((cook.runs_with_usage, cook.usage), (0, None));
        let inspector = row(&rows, RunRole::Inspector, Agent::Claude, Some("opus"));
        assert_eq!((inspector.runs, inspector.runs_with_usage), (5, 2));
        assert_eq!(
            inspector.usage.map(|u| (u.input_tokens, u.output_tokens)),
            Some((1_400, 280))
        );
        let look = Look::plain("2026-12-21T12:00:00Z", "/home/dana");
        let lines = table(&rows, &look);
        let line = |role: &str, model: &str| {
            lines
                .iter()
                .find(|l| l.starts_with(role) && l.contains(model))
                .cloned()
                .unwrap_or_else(|| unreachable!("{role} {model}: {lines:#?}"))
        };
        assert!(line("cook", "opus").ends_with('—'), "{lines:#?}");
        assert!(
            line("inspector", "opus").contains("1.5k in · 280 out (2 of 5 runs)"),
            "{lines:#?}"
        );
        assert!(
            line("inspector", "gpt-6-sol").contains("1.2k in · 60 out"),
            "codex's reported usage, cache read included: {lines:#?}"
        );
        assert!(
            line("expediter", "sonnet").contains("(1 of 2 runs)"),
            "an end written before its start still pairs: {lines:#?}"
        );
    }

    #[test]
    fn a_fallback_run_counts_for_the_agent_and_model_that_ran_it() {
        let rows = rows();
        let codex = row(&rows, RunRole::Inspector, Agent::Codex, Some("gpt-6-sol"));
        assert_eq!(
            codex.runs, 1,
            "acme-i2's Codex launch ran on Claude: {rows:#?}"
        );
    }

    #[test]
    fn an_empty_ledger_gives_no_rows_and_unreadable_lines_are_counted() {
        assert_eq!(compute(&[]), [] as [ModelStats; 0]);
        let stray = concat!(
            r#"{"event":"ended","at":"t","run":"x-i9#1","agent":"claude","exit":0}"#,
            "\n",
            "garbage\n",
            r#"{"event":"started","at":"t","task":"x-i1","role":"cook","agent":"claude"}"#,
            "\n"
        );
        let report = report(&kitchn_core::parse_runs(stray));
        assert!(report.rows.is_empty(), "an end with no start is no run");
        assert_eq!(
            report.unreadable_lines, 2,
            "old or broken lines are counted"
        );
        assert_eq!(
            unreadable_note(2).as_deref(),
            Some("2 unreadable lines in the run ledger, left out")
        );
        assert_eq!(unreadable_note(0), None);
    }

    #[test]
    fn the_report_serializes_as_camel_case_json_with_null_for_unknowns() {
        let report = report(&kitchn_core::parse_runs(FIXTURE));
        let json = serde_json::to_value(&report).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(json.get("unreadableLines"), Some(&serde_json::json!(0)));
        let cook = json
            .get("rows")
            .and_then(serde_json::Value::as_array)
            .and_then(|rows| {
                rows.iter()
                    .find(|r| r["role"] == "cook" && r["agent"] == "codex")
            })
            .cloned()
            .unwrap_or_default();
        assert_eq!(cook["roundsToPass"], serde_json::json!(2.0));
        assert_eq!(cook["usage"], serde_json::Value::Null);
        assert_eq!(cook["findings"]["high"], serde_json::json!(2));
    }

    #[test]
    fn token_counts_are_short() {
        assert_eq!(tokens(0), "0");
        assert_eq!(tokens(999), "999");
        assert_eq!(tokens(1_000), "1.0k");
        assert_eq!(tokens(12_345), "12.3k");
        assert_eq!(tokens(4_150_000), "4.1M");
        assert_eq!(tokens(u64::MAX), "1844674407370.9M");
    }
}
