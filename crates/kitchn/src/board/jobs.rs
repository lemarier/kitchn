//! The board's Jobs view: each background job (`kitchn job`) with its
//! state, name, owner, how long ago it started, how far it is (a count, a
//! bar and the time left) and its log's last line; a running job whose
//! log stays unchanged is flagged quiet. Running jobs first, then the ones
//! that ended. On a phone each job takes two rows.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use super::look::{self, ASK, BAD, BUSY, GOOD, age, cut, quiet};
use crate::jobs::{JobRow, JobState, Progress, span};

/// The width of the state column: "gone (no end line)" and a space.
const STATE: usize = 19;

/// The width of a progress bar, in cells.
const BAR: u64 = 10;

/// `9/17 ██████░░░░ ~13m left`: how far a job is.
fn progress_text(p: Progress) -> String {
    let filled = p
        .count
        .done
        .min(p.count.total)
        .saturating_mul(BAR)
        .checked_div(p.count.total)
        .unwrap_or(0);
    let bar: String = (0..BAR)
        .map(|i| if i < filled { '█' } else { '░' })
        .collect();
    let left = p
        .eta_secs
        .map(|s| format!(" ~{} left", span(s)))
        .unwrap_or_default();
    format!("{}/{} {bar}{left}", p.count.done, p.count.total)
}

/// What a job's state reads, and its colour: quiet over running.
fn state_of(r: &JobRow) -> (String, Style) {
    match r.state {
        Some(JobState::Running) if r.quiet => (
            format!("quiet {}", span(r.log_age)),
            Style::new().fg(ASK).bold(),
        ),
        Some(JobState::Running) => ("running".into(), Style::new().fg(BUSY)),
        Some(st @ JobState::Ended(_)) => (st.to_string(), Style::new().fg(GOOD)),
        Some(st @ JobState::Failed(_)) => (st.to_string(), Style::new().fg(BAD).bold()),
        Some(st @ JobState::Gone) => (st.to_string(), quiet()),
        None => ("unknown".into(), Style::new().fg(BAD)),
    }
}

/// `text` padded with spaces to `room` columns, cut to fit.
fn padded(text: &str, room: usize) -> String {
    let shown = cut(text, room);
    let pad = room.saturating_sub(look::width(&shown));
    format!("{shown}{}", " ".repeat(pad))
}

/// One job's rows at `room` columns: on a wide pane its state, name,
/// owner and start on one row, its progress and its log's last line under
/// them; on a phone its state, name and start, then its owner, progress
/// and last line.
fn job_lines(r: &JobRow, now: &str, room: usize, phone: bool) -> [Line<'static>; 2] {
    let (state, style) = state_of(r);
    let started = age(&r.started_at, now);
    let logged = r.last_line.as_deref().unwrap_or("(nothing logged)");
    let last = match r.progress {
        Some(p) => format!("{} · {logged}", progress_text(p)),
        None => logged.to_owned(),
    };
    if phone {
        let state = format!("{state} ");
        let used = look::width(&state) + look::width(&started) + 1;
        return [
            Line::from(vec![
                Span::styled(state, style),
                Span::from(padded(&r.name, room.saturating_sub(used))).bold(),
                Span::styled(format!(" {started}"), quiet()),
            ]),
            Line::from(Span::styled(
                cut(&format!("  {} · {last}", r.owner), room),
                quiet(),
            )),
        ];
    }
    let name_room = room.saturating_sub(STATE + 6 + 30).clamp(12, 40);
    let head = vec![
        Span::styled(padded(&state, STATE), style),
        Span::from(format!("#{:<4}", r.id.to_string())),
        Span::from(padded(&r.name, name_room)).bold(),
        Span::from(" "),
        Span::styled(padded(&r.owner, 24), quiet()),
        Span::styled(format!(" {started}"), quiet()),
    ];
    [
        Line::from(head),
        Line::from(Span::styled(
            cut(&format!("{}{last}", " ".repeat(STATE + 5)), room),
            quiet(),
        )),
    ]
}

/// Every row of the view for `rows` at `room` columns, at most `height`
/// of them: a heading per group, two rows per job, and a last row naming
/// how many more `kitchn job list` shows when they do not all fit.
pub(super) fn lines(
    rows: &[JobRow],
    now: &str,
    room: usize,
    height: usize,
    phone: bool,
) -> Vec<Line<'static>> {
    let (running, ended): (Vec<&JobRow>, Vec<&JobRow>) = rows
        .iter()
        .partition(|r| r.state == Some(JobState::Running));
    let total = rows.len();
    let mut out = Vec::new();
    let mut shown = 0;
    'all: for (title, group, color) in [("RUNNING", &running, BUSY), ("ENDED", &ended, GOOD)] {
        let mut head = Vec::new();
        if !out.is_empty() {
            head.push(Line::from(""));
        }
        head.push(look::heading(title, group.len(), color, room));
        for r in group {
            // Room for the job, its heading if not yet shown, and the row
            // that says more follow.
            let more = usize::from(total > shown + 1);
            if out.len() + head.len() + 2 + more > height {
                break 'all;
            }
            out.append(&mut head);
            out.extend(job_lines(r, now, room, phone));
            shown += 1;
        }
    }
    if shown < total {
        out.push(Line::from(Span::styled(
            cut(&format!("+{} more: kitchn job list", total - shown), room),
            quiet(),
        )));
    }
    out
}

/// Draws the Jobs view in `area`.
pub(super) fn draw(frame: &mut Frame, area: Rect, rows: &[JobRow], now: &str) {
    let room = usize::from(area.width);
    if rows.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                cut(
                    "no background jobs: an agent starts one with kitchn job start",
                    room,
                ),
                quiet(),
            ))),
            area,
        );
        return;
    }
    let phone = area.width < look::PHONE;
    let text = lines(rows, now, room, usize::from(area.height), phone);
    frame.render_widget(Paragraph::new(text), area);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::{EndedBy, FailedBy};
    use std::path::PathBuf;

    fn row(id: u32, state: Option<JobState>, quiet: bool) -> JobRow {
        JobRow {
            id: crate::jobs::JobId::of(id),
            owner: "acme-i37".into(),
            project: "acme".into(),
            name: "poster".into(),
            command: "python3 post.py".into(),
            state,
            exit: state.and_then(JobState::exit),
            started_at: "2026-12-21T10:00:00Z".into(),
            log: PathBuf::from("/tmp/post.log"),
            last_line: Some("posted 13/40".into()),
            log_age: 45 * 60,
            quiet,
            progress: None,
        }
    }

    fn text(lines: &[Line<'_>]) -> Vec<String> {
        lines
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.to_string())
                    .collect::<String>()
            })
            .map(|l| l.trim_end().to_owned())
            .collect()
    }

    const NOW: &str = "2026-12-21T12:00:00Z";

    #[test]
    fn a_job_shows_its_state_name_owner_start_and_last_line() {
        let rows = [row(3, Some(JobState::Running), false)];
        let shown = text(&lines(&rows, NOW, 100, 20, false));
        assert_eq!(
            shown,
            [
                format!("RUNNING{}1", " ".repeat(92)),
                format!(
                    "running{}#3   poster{} acme-i37{} 2h",
                    " ".repeat(12),
                    " ".repeat(34),
                    " ".repeat(16)
                ),
                format!("{}posted 13/40", " ".repeat(24)),
            ]
        );
    }

    #[test]
    fn a_job_that_ended_says_how() {
        let rows = [
            row(1, Some(JobState::Ended(EndedBy::DoneLine)), false),
            row(2, Some(JobState::Failed(FailedBy::Exit(2))), false),
            row(3, Some(JobState::Failed(FailedBy::FailLine)), false),
            row(4, Some(JobState::Gone), false),
        ];
        let shown = text(&lines(&rows, NOW, 100, 20, false));
        let states: Vec<&str> = shown
            .iter()
            .filter_map(|l| l.split_once(" #").map(|(state, _)| state.trim_end()))
            .collect();
        assert_eq!(
            states,
            [
                "ended",
                "failed (exit 2)",
                "failed (fail line)",
                "gone (no end line)"
            ]
        );
    }

    #[test]
    fn a_job_with_progress_shows_its_count_bar_and_time_left() {
        let mut r = row(3, Some(JobState::Running), false);
        r.progress = Some(Progress {
            count: crate::job_log::Count { done: 9, total: 17 },
            eta_secs: Some(800),
        });
        let shown = text(&lines(std::slice::from_ref(&r), NOW, 100, 20, false));
        assert_eq!(
            shown.get(2).map(String::as_str),
            Some(&*format!(
                "{}9/17 █████░░░░░ ~13m left · posted 13/40",
                " ".repeat(24)
            ))
        );
        let phone = text(&lines(std::slice::from_ref(&r), NOW, 60, 20, true));
        assert_eq!(
            phone.get(2).map(String::as_str),
            Some("  acme-i37 · 9/17 █████░░░░░ ~13m left · posted 13/40")
        );
        // Past its total, the bar is full; done, no time is left to say.
        r.progress = Some(Progress {
            count: crate::job_log::Count {
                done: 20,
                total: 17,
            },
            eta_secs: None,
        });
        let shown = text(&lines(&[r], NOW, 100, 20, false));
        assert_eq!(
            shown.get(2).map(String::as_str),
            Some(&*format!(
                "{}20/17 ██████████ · posted 13/40",
                " ".repeat(24)
            ))
        );
    }

    #[test]
    fn a_quiet_job_says_how_long_its_log_has_been_still() {
        let rows = [
            row(1, Some(JobState::Running), true),
            row(2, Some(JobState::Failed(FailedBy::Exit(3))), false),
            row(4, None, false),
        ];
        let shown = text(&lines(&rows, NOW, 100, 20, false));
        assert!(
            shown
                .get(1)
                .is_some_and(|l| l.starts_with("quiet 45m          #1")),
            "{shown:?}"
        );
        assert_eq!(shown.get(3).map(String::as_str), Some(""));
        assert!(
            shown.get(4).is_some_and(|l| l.starts_with("ENDED")),
            "{shown:?}"
        );
        assert!(
            shown
                .get(5)
                .is_some_and(|l| l.starts_with("failed (exit 3)    #2")),
            "{shown:?}"
        );
        assert!(
            shown
                .get(7)
                .is_some_and(|l| l.starts_with("unknown            #4")),
            "{shown:?}"
        );
    }

    #[test]
    fn on_a_phone_a_job_takes_two_short_rows() {
        let rows = [row(1, Some(JobState::Running), true)];
        let shown = text(&lines(&rows, NOW, 40, 20, true));
        assert_eq!(
            shown.get(1..),
            Some(
                &[
                    format!("quiet 45m poster{} 2h", " ".repeat(21)),
                    "  acme-i37 · posted 13/40".to_owned(),
                ][..]
            )
        );
        assert!(shown.iter().all(|l| look::width(l) <= 40));
    }

    #[test]
    fn jobs_that_do_not_fit_are_counted() {
        let rows: Vec<JobRow> = (1..=5)
            .map(|n| row(n, Some(JobState::Running), false))
            .collect();
        let shown = text(&lines(&rows, NOW, 100, 6, false));
        assert_eq!(shown.len(), 6);
        assert_eq!(
            shown.last().map(String::as_str),
            Some("+3 more: kitchn job list")
        );
        // Exactly enough room: no such row.
        assert_eq!(lines(&rows, NOW, 100, 11, false).len(), 11);
        assert!(lines(&[], NOW, 100, 5, false).is_empty());
    }
}
