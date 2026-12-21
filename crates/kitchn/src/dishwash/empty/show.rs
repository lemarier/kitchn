//! What `--empty` and `--trim` print, and what `kitchn status` says of the
//! trash.

use std::fmt::Write as _;
use std::path::PathBuf;

use anyhow::{Result, bail};
use kitchn_core::Home;

use super::{Action, Outcome, Row};
use crate::dishwash::entries;
use crate::human::{Cell, Glyph, Look, Table, Tone, shell_word};
use crate::util::{human_kb, now_utc};

/// Which command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::dishwash) enum Kind {
    /// `--empty`.
    Empty,
    /// `--trim`.
    Trim,
}

impl Kind {
    const fn flag(self) -> &'static str {
        match self {
            Self::Empty => "--empty",
            Self::Trim => "--trim",
        }
    }

    const fn key(self) -> &'static str {
        match self {
            Self::Empty => "empty",
            Self::Trim => "trim",
        }
    }
}

/// The ids as shell words after a command.
pub(in crate::dishwash) fn words(ids: &[String]) -> String {
    ids.iter()
        .map(|id| " ".to_owned() + &shell_word(id))
        .collect()
}

/// Bytes as `1.5G` or `340M`.
fn size(bytes: Option<u64>) -> String {
    bytes.map_or_else(|| "?".into(), |b| human_kb(b / 1024))
}

/// What a row frees, for its command.
fn frees(kind: Kind, row: &Row) -> u64 {
    match (kind, &row.outcome) {
        (Kind::Empty, Outcome::Would(Action::Empty)) => row.assessed.size.unwrap_or(0),
        (Kind::Trim, Outcome::Would(Action::Trim)) => row.assessed.rebuildable.unwrap_or(0),
        (Kind::Empty | Kind::Trim, _) => 0,
    }
}

/// Whether a row goes (or went), rather than stays.
const fn goes(row: &Row) -> bool {
    matches!(row.outcome, Outcome::Would(_) | Outcome::Done(_))
}

/// What a row says: what it does, or why it stays. Errors point at a
/// scoped preview, never at a confirmation.
fn what(kind: Kind, row: &Row) -> String {
    let a = &row.assessed;
    match &row.outcome {
        Outcome::Would(Action::Finish) | Outcome::Done(Action::Finish) => {
            "checkout already removed; records it".into()
        }
        Outcome::Would(Action::Trim) | Outcome::Done(Action::Trim) => a
            .cargo
            .iter()
            .map(|d| format!("cargo clean in {d}"))
            .chain(a.node.iter().map(|n| format!("rm {n}/")))
            .collect::<Vec<_>>()
            .join(", "),
        Outcome::Would(Action::Empty) => "git worktree remove".into(),
        Outcome::Done(Action::Empty) => String::new(),
        Outcome::Kept(why) => why.to_string(),
        Outcome::Partial(why) => format!(
            "partly done: {why}; preview it again: kitchn dishwash {} {}",
            kind.flag(),
            shell_word(&row.name)
        ),
        Outcome::Failed(why) => format!(
            "{why}; preview it again: kitchn dishwash {} {}",
            kind.flag(),
            shell_word(&row.name)
        ),
    }
}

/// What `--empty` or `--trim` prints: a summary, what goes, what a run cut
/// short does, what stays and why, then after a preview the confirmation
/// bound to it: its token and the names it covers.
pub(in crate::dishwash) fn render(
    look: &Look,
    kind: Kind,
    rows: &[Row],
    confirm: bool,
    token: &str,
) -> String {
    if rows.is_empty() {
        return match kind {
            Kind::Empty => "The trash is empty.\n".into(),
            Kind::Trim => "No build output to trim.\n".into(),
        };
    }
    let go = rows.iter().filter(|r| goes(r)).count();
    let kept = rows.len() - go;
    let freed: u64 = rows.iter().map(|r| frees(kind, r)).sum();
    let verb = match kind {
        Kind::Empty => "emptied",
        Kind::Trim => "trimmed",
    };
    let mut text = if confirm {
        let done = rows
            .iter()
            .filter(|r| matches!(r.outcome, Outcome::Done(_)))
            .count();
        look.summary(Glyph::Done, &format!("{verb} {done} · kept {kept}"))
    } else {
        format!(
            "{go} can be {verb} ({}) · {kept} kept   (preview: nothing was deleted)",
            size(Some(freed))
        )
    };
    text.push('\n');
    let heading = match (kind, confirm) {
        (Kind::Empty, false) => "EMPTY",
        (Kind::Empty, true) => "EMPTIED",
        (Kind::Trim, false) => "TRIM",
        (Kind::Trim, true) => "TRIMMED",
    };
    for (going, heading) in [(true, heading), (false, "KEEP")] {
        let mut table = Table::with_flex(5);
        for r in rows.iter().filter(|r| goes(r) == going) {
            let age = r
                .trashed_at
                .as_deref()
                .map(|t| look.ago(t))
                .filter(|a| !a.is_empty())
                .unwrap_or_else(|| "worktree".into());
            let proof = r
                .assessed
                .evidence
                .map_or_else(String::new, |e| e.to_string());
            let (big, small) = match kind {
                Kind::Empty => (
                    size(r.assessed.size),
                    format!("{} rebuildable", size(r.assessed.rebuildable)),
                ),
                Kind::Trim => (size(r.assessed.rebuildable), String::new()),
            };
            table.row(vec![
                Cell::new(r.name.as_str()),
                Cell::new(age).right(),
                Cell::new(big).right(),
                Cell::new(small).tone(Tone::Dim),
                Cell::new(proof),
                Cell::new(what(kind, r)).tone(if going { Tone::Dim } else { Tone::Owner }),
            ]);
        }
        if table.is_empty() {
            continue;
        }
        let _ = write!(text, "\n{}\n", look.section(heading));
        for line in table.lines(look, 2) {
            let _ = writeln!(text, "{line}");
        }
    }
    let acting: Vec<String> = rows
        .iter()
        .filter(|r| matches!(r.outcome, Outcome::Would(_)))
        .map(|r| r.name.clone())
        .collect();
    if !confirm && !acting.is_empty() {
        let keeps = match kind {
            Kind::Empty => "git worktree remove, which refuses changes; pins and branches stay",
            Kind::Trim => "cargo clean and node_modules/ only; checkouts stay",
        };
        let _ = writeln!(
            text,
            "\n{}",
            look.next(&format!(
                "kitchn dishwash {} --confirm={token}{}, once the owner approves   ({keeps}; refused if anything changed)",
                kind.flag(),
                words(&acting)
            ))
        );
    } else if confirm && kind == Kind::Empty && go > 0 {
        text.push_str(
            "\npins and branches stay: kitchn dishwash --restore <task> checks the work out again\n",
        );
    }
    text
}

/// An error when a deletion failed midway, after the output said which.
pub(in crate::dishwash) fn failed(rows: &[Row]) -> Result<()> {
    let n = rows
        .iter()
        .filter(|r| matches!(r.outcome, Outcome::Failed(_) | Outcome::Partial(_)))
        .count();
    if n > 0 {
        bail!("{n} could not be finished, or only partly; see above");
    }
    Ok(())
}

/// Where the last unscoped previews' figures are kept for `kitchn status`.
fn figures_path(home: &Home) -> PathBuf {
    home.root().join("dishwash-preview.json")
}

/// What a run found it can free, as `status` reads it.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Figure {
    at: String,
    bytes: u64,
    count: usize,
}

/// The figures by command.
type Figures = std::collections::BTreeMap<String, Figure>;

fn figures(home: &Home) -> Figures {
    std::fs::read_to_string(figures_path(home))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

/// Keeps what an unscoped run found it can free now: after a preview, what
/// it would delete; after a confirmation, what is still waiting (nothing).
pub(in crate::dishwash) fn remember(home: &Home, kind: Kind, rows: &[Row]) {
    let mut all = figures(home);
    let waiting: Vec<&Row> = rows
        .iter()
        .filter(|r| matches!(r.outcome, Outcome::Would(_)))
        .collect();
    all.insert(
        kind.key().into(),
        Figure {
            at: now_utc(),
            bytes: waiting.iter().map(|r| frees(kind, r)).sum(),
            count: waiting.len(),
        },
    );
    let path = figures_path(home);
    let tmp = path.with_extension("json.tmp");
    let saved = serde_json::to_string_pretty(&all)
        .map_err(|e| e.to_string())
        .and_then(|text| kitchn_core::private::write(&tmp, text).map_err(|e| e.to_string()))
        .and_then(|()| std::fs::rename(&tmp, &path).map_err(|e| e.to_string()));
    if let Err(e) = saved {
        eprintln!("kitchn: could not keep the figures for status: {e}");
    }
}

/// The trash's line for `kitchn status`: how many entries it holds and
/// their size on disk, then what the last unscoped `--empty` and `--trim`
/// previews found they can free, and when. `None` with nothing to say.
#[must_use]
pub fn trash_line(home: &Home) -> Option<String> {
    let paths: Vec<PathBuf> = entries(home)
        .ok()?
        .into_iter()
        .filter_map(|(_, e)| e.ok())
        .map(|e| e.path)
        .filter(|p| p.is_dir())
        .collect();
    let known = figures(home);
    let trimmable = known.get(Kind::Trim.key()).filter(|f| f.bytes > 0);
    if paths.is_empty() && trimmable.is_none() {
        return None;
    }
    let mut line = String::from("trash: ");
    if paths.is_empty() {
        line.push_str("empty");
    } else {
        let out = std::process::Command::new("du")
            .arg("-sk")
            .args(&paths)
            .output()
            .ok();
        let kb: Option<u64> = out.filter(|o| o.status.success()).and_then(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .map(|l| {
                    l.split_whitespace()
                        .next()
                        .and_then(|n| n.parse::<u64>().ok())
                })
                .sum()
        });
        let _ = write!(
            line,
            "{} entr{}, {} on disk",
            paths.len(),
            if paths.len() == 1 { "y" } else { "ies" },
            kb.map_or_else(|| "?".to_owned(), human_kb)
        );
    }
    let now = now_utc();
    let said: Vec<String> = [Kind::Empty, Kind::Trim]
        .into_iter()
        .filter_map(|k| {
            let f = known.get(k.key())?;
            Some(format!(
                "{} frees {} (as previewed {} ago)",
                k.flag(),
                size(Some(f.bytes)),
                crate::human::ago(&f.at, &now)
            ))
        })
        .collect();
    if said.is_empty() {
        line.push_str("; kitchn dishwash --empty and --trim preview what they can free");
    } else {
        let _ = write!(line, "; {}", said.join(", "));
    }
    Some(line)
}
