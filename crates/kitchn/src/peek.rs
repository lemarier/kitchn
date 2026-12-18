//! `kitchn peek <id>`: a task's latest screen and activity, without opening
//! its tab — for the sous-chef to see whether a cook is stuck.
//!
//! The screen is captured when peek runs, from the pane the record names at
//! that moment, and its header gives the capture time. In the activity
//! section the heartbeat's notes of the agent's last message read `said`,
//! so no activity line can be taken for the screen section's header (a
//! reader cutting peek's output at the first "screen" once stopped at such
//! a note and saw it as the latest screen).

use std::fmt::Write as _;

use anyhow::Result;
use kitchn_core::{ActivityKind, Home, Rex, RexCli, TaskId, recent_activity, state_of};

use crate::human::{Cell, Glyph, Look, Table, Tone};
use crate::util::now_utc;

/// How many activity entries peek shows.
const FEED: usize = 12;

/// `kitchn peek ID [--lines N]`. The state and activity print before the
/// screen is captured, even when it cannot be; that failure is then the
/// error.
pub fn run_peek(id: &str, lines: usize) -> Result<()> {
    let home = Home::from_env()?;
    let look = crate::human::Look::stdout();
    let (head, screen) = peek(
        &look,
        &home,
        &RexCli::from_env(),
        &TaskId::new(id)?,
        lines,
        now_utc,
    )?;
    print!("{head}");
    print!("{}", screen?);
    Ok(())
}

/// How an activity kind reads in peek: its name, but `said` for the
/// heartbeat's note of the agent's last message.
fn label(kind: ActivityKind) -> String {
    if kind == ActivityKind::Screen {
        "said".into()
    } else {
        kind.to_string()
    }
}

/// The colour of an activity kind: questions wait on someone, events are
/// detail.
fn tone(kind: ActivityKind) -> Tone {
    if kind == ActivityKind::Question {
        Tone::Owner
    } else if kind == ActivityKind::Ping {
        Tone::Work
    } else {
        Tone::Dim
    }
}

/// Peek's text for task `id`: its state and activity, then the last
/// `lines` of its pane, captured now (`now` gives the capture time), or why
/// they could not be.
fn peek(
    look: &Look,
    home: &Home,
    rex: &impl Rex,
    id: &TaskId,
    lines: usize,
    now: impl Fn() -> String,
) -> Result<(String, Result<String>)> {
    let meta = home.load(id)?;
    // Reading a Codex cook's state captures its screen too: a refusal there
    // still leaves the activity to read.
    let state = state_of(home, &meta, rex);
    let feed = recent_activity(home, id, FEED);
    let (glyph, state) = match state {
        Ok(s) => (Glyph::of_state(&s), s.to_string()),
        Err(e) => (Glyph::Failed, format!("state unavailable ({e:#})")),
    };
    let heard = feed
        .last()
        .map(|a| a.at.as_str())
        .or(meta.created_at.as_deref())
        .map(|at| look.ago(at))
        .filter(|a| !a.is_empty())
        .map_or_else(String::new, |a| match a.as_str() {
            "now" => " · heard just now".to_owned(),
            _ => format!(" · heard {a} ago"),
        });
    let mut out = String::new();
    writeln!(
        out,
        "{}",
        look.summary(
            glyph,
            &format!(
                "{} · {} · {state} · {}{heard}",
                crate::human::id_named(&meta),
                meta.role,
                meta.agent
            )
        )
    )?;
    if let Some(branch) = &meta.branch {
        writeln!(out, "  branch {branch}")?;
    }
    writeln!(
        out,
        "\n{}   {}",
        look.section("ACTIVITY"),
        look.paint(Tone::Dim, "newest last")
    )?;
    if feed.is_empty() {
        writeln!(out, "  nothing recorded")?;
    }
    let mut table = Table::default();
    for a in &feed {
        let checkpoint = a.head.as_deref().map_or_else(String::new, |h| {
            format!("{h}{}", if a.dirty { "+" } else { "" })
        });
        table.row(vec![
            Cell::new(look.ago(&a.at)).right(),
            Cell::new(label(a.kind)).tone(tone(a.kind)),
            Cell::new(checkpoint).tone(Tone::Dim),
            Cell::new(a.text.as_str()),
        ]);
    }
    for line in table.lines(look, 2) {
        writeln!(out, "{line}")?;
    }
    Ok((out, screen(look, home, rex, id, lines, &now)))
}

/// The screen section: the pane the record names now (a reopen or a fix
/// round may have moved the task to a new one since it was first read).
fn screen(
    look: &Look,
    home: &Home,
    rex: &impl Rex,
    id: &TaskId,
    lines: usize,
    now: &impl Fn() -> String,
) -> Result<String> {
    let mut out = String::new();
    match home.load(id)?.block {
        Some(b) => {
            let tail = rex.screen_tail(&b, lines)?;
            writeln!(
                out,
                "\n{}   {b}, captured {} (last {lines} lines)",
                look.section("SCREEN"),
                now()
            )?;
            match tail {
                Some(tail) => writeln!(out, "{}", tail.trim_end())?,
                None => writeln!(out, "(its tab is closed)")?,
            }
        }
        None => writeln!(out, "\n{}\n(no tab)", look.section("SCREEN"))?,
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    use kitchn_core::{
        Activity, Agent, BlockId, ProgramStatus, Role, StatusRecord, TaskMeta, record_activity,
    };

    /// A pane per block: block `n` shows `screen n`, captures counted. With
    /// `reopen`, reading the status moves the task to `block:3`, as a
    /// reopen in the middle of a peek would.
    struct Panes {
        captures: RefCell<Vec<String>>,
        reopen: Option<std::path::PathBuf>,
    }

    impl Rex for Panes {
        fn program_status(&self, _: &BlockId) -> kitchn_core::Result<Option<ProgramStatus>> {
            if let Some(root) = &self.reopen {
                cook(&Home::new(root), Some("block:3"));
            }
            Ok(Some(ProgramStatus {
                records: vec![StatusRecord {
                    id: None,
                    state: "working".into(),
                    kind: None,
                    msg: None,
                }],
            }))
        }
        fn screen_tail(&self, b: &BlockId, _: usize) -> kitchn_core::Result<Option<String>> {
            self.captures.borrow_mut().push(b.to_string());
            if b.as_str() == "block:refused" {
                return Err(kitchn_core::Error::Rex {
                    command: "capture".into(),
                    message: "refused".into(),
                });
            }
            Ok((b.as_str() != "block:gone")
                .then(|| format!("screen {}\n\n", b.as_str().trim_start_matches("block:"))))
        }
    }

    fn panes() -> Panes {
        Panes {
            captures: RefCell::new(Vec::new()),
            reopen: None,
        }
    }

    fn cook(home: &Home, block: Option<&str>) -> TaskId {
        cook_with(home, block, Agent::Claude)
    }

    fn cook_with(home: &Home, block: Option<&str>, agent: Agent) -> TaskId {
        let id = TaskId::new("shop-i3").unwrap_or_else(|e| unreachable!("{e}"));
        let meta = TaskMeta {
            id: id.clone(),
            role: Role::Cook,
            repo: "o/shop".into(),
            root: "/src/shop".into(),
            worktree: None,
            agent,
            window: None,
            block: block.map(|b| BlockId::new(b).unwrap_or_else(|e| unreachable!("{e}"))),
            issue: Some(3),
            pr: None,
            branch: Some("d/fix".into()),
            subject: None,
            created_at: None,
            released_at: None,
            done: None,
            extra: BTreeMap::new(),
        };
        home.save(&meta).unwrap_or_else(|e| unreachable!("{e}"));
        id
    }

    const AT: &str = "2026-12-18T10:34:52Z";

    fn look() -> Look {
        Look::plain(AT, "/nowhere")
    }

    /// Peek's whole text, as `run_peek` prints it.
    fn whole(home: &Home, rex: &impl Rex, id: &TaskId, lines: usize) -> Result<String> {
        let (head, screen) = peek(&look(), home, rex, id, lines, || AT.into())?;
        Ok(head + &screen?)
    }

    #[test]
    fn the_screen_is_captured_now_from_the_records_pane() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let id = cook(&home, Some("block:2"));
        let rex = panes();
        let text = whole(&home, &rex, &id, 40).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(
            text.ends_with(
                "\nSCREEN   block:2, captured 2026-12-18T10:34:52Z (last 40 lines)\nscreen 2\n"
            ),
            "{text}"
        );
        // Each peek captures again.
        let _ = whole(&home, &rex, &id, 40);
        assert_eq!(*rex.captures.borrow(), ["block:2", "block:2"]);
    }

    #[test]
    fn a_task_reopened_during_the_peek_shows_its_new_pane() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let id = cook(&home, Some("block:2"));
        let rex = Panes {
            reopen: Some(tmp.path().to_path_buf()),
            ..panes()
        };
        let text = whole(&home, &rex, &id, 40).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(
            text.ends_with(
                "SCREEN   block:3, captured 2026-12-18T10:34:52Z (last 40 lines)\nscreen 3\n"
            ),
            "{text}"
        );
        assert_eq!(*rex.captures.borrow(), ["block:3"]);
    }

    #[test]
    fn a_heartbeat_note_never_reads_as_the_screen_header() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let id = cook(&home, Some("block:2"));
        let note = Activity::new("2026-12-18T10:00:10Z", ActivityKind::Screen, "Labels fixed");
        record_activity(&home, &id, &note).unwrap_or_else(|e| unreachable!("{e}"));
        let text = whole(&home, &panes(), &id, 40).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(text.contains("\n  34m  said  Labels fixed\n"), "{text}");
        // Only the screen section's header says "screen".
        let screens: Vec<&str> = text
            .lines()
            .filter(|l| l.to_lowercase().contains("screen"))
            .collect();
        assert_eq!(
            screens,
            [
                "SCREEN   block:2, captured 2026-12-18T10:34:52Z (last 40 lines)",
                "screen 2"
            ]
        );
    }

    #[test]
    fn a_closed_or_missing_tab_is_said() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let id = cook(&home, Some("block:gone"));
        let text = whole(&home, &panes(), &id, 5).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(
            text.ends_with("captured 2026-12-18T10:34:52Z (last 5 lines)\n(its tab is closed)\n"),
            "{text}"
        );
        let id = cook(&home, None);
        let text = whole(&home, &panes(), &id, 5).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(text.ends_with("\nSCREEN\n(no tab)\n"), "{text}");
    }

    #[test]
    fn a_refused_capture_keeps_the_state_and_activity() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let id = cook(&home, Some("block:refused"));
        let note = Activity::new("2026-12-18T10:00:10Z", ActivityKind::Ping, "tests green");
        record_activity(&home, &id, &note).unwrap_or_else(|e| unreachable!("{e}"));
        let (head, screen) = peek(&look(), &home, &panes(), &id, 5, || AT.into())
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            head,
            "shop-i3 (#3 fix) · cook · working · claude · heard 34m ago\n  branch d/fix\n\n\
             ACTIVITY   newest last\n  34m  ping  tests green\n"
        );
        let err = screen.err().map(|e| e.to_string()).unwrap_or_default();
        assert!(err.contains("refused"), "{err}");
    }

    #[test]
    fn a_codex_cook_whose_capture_is_refused_still_shows_its_activity() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        // Reading a working Codex cook's state reads its screen: refused.
        let id = cook_with(&home, Some("block:refused"), Agent::Codex);
        let note = Activity::new("2026-12-18T10:00:10Z", ActivityKind::Ping, "tests green");
        record_activity(&home, &id, &note).unwrap_or_else(|e| unreachable!("{e}"));
        let rex = panes();
        let (head, screen) = peek(&look(), &home, &rex, &id, 5, || AT.into())
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(
            head.starts_with("shop-i3 (#3 fix) · cook · state unavailable ("),
            "{head}"
        );
        assert!(head.ends_with("  34m  ping  tests green\n"), "{head}");
        assert!(screen.is_err());
        // The state's capture came first, then the screen's.
        assert_eq!(rex.captures.borrow().len(), 2);
    }

    #[test]
    fn an_unknown_task_is_an_error() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let id = TaskId::new("shop-none").unwrap_or_else(|e| unreachable!("{e}"));
        assert!(whole(&home, &panes(), &id, 5).is_err());
    }
}
