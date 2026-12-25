//! The System view (usage, disk, load and the queue, the watcher, the sous-chefs, kitchn's
//! version) and, on a phone, the More page that holds the views the tab
//! row has no room for.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Stylize;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use super::look::{self, ACCENT, BAD, GOOD, quiet};
use super::{App, Hit, Snapshot, View};
use crate::palette::WARN;

pub(super) use crate::disk::{Disk, size};

/// How the sous-chefs show in a header: "● sous-chef" for one, by name for
/// several when `named`, else their dots and "sous-chefs".
pub(super) fn sous_label(snap: &Snapshot, named: bool) -> String {
    // Not asked yet is not unknown.
    let dot = |s: &super::SousRow| {
        if s.read {
            super::rail::sous_dot(s.alive)
        } else {
            super::READING
        }
    };
    let fresh = |f| if f { " fresh" } else { "" };
    match snap.sous.as_slice() {
        [] => String::new(),
        [one] => format!(
            "{} sous-chef{}{}",
            dot(one),
            fresh(one.fresh),
            one.context
                .as_ref()
                .map_or_else(String::new, |c| format!(" {}", c.short()))
        ),
        many if named => many
            .iter()
            .map(|s| format!("{} {}{}", dot(s), s.name, fresh(s.fresh)))
            .collect::<Vec<_>>()
            .join(" "),
        many => format!("{} sous-chefs", many.iter().map(dot).collect::<String>()),
    }
}

/// How many of the watcher's events the System view shows.
pub(super) const EVENTS: usize = 20;

/// The More page's entries, in order: the views the phone's tab row
/// leaves out, then System.
pub(super) const MORE: [Hit; 5] = [
    Hit::View(View::Todo),
    Hit::View(View::Jobs),
    Hit::View(View::Memory),
    Hit::View(View::Setup),
    Hit::System,
];

/// The More page: a way back, then each entry with its number and count,
/// each a tap target.
pub(super) fn draw_more(app: &App, frame: &mut Frame, area: Rect) {
    let area = look::inset(area, 1);
    let mut lines = vec![Line::from(Span::from("‹ back").fg(ACCENT)), Line::default()];
    let mut hits = app.hits.borrow_mut();
    hits.push((Rect::new(area.x, area.y, 6.min(area.width), 1), Hit::Back));
    for (n, hit) in (1..).zip(MORE) {
        let mut spans = vec![Span::from(format!("{n}  ")).fg(ACCENT).bold()];
        spans.extend(match hit {
            Hit::View(view) => super::rail::view_label(app, view),
            Hit::System | Hit::Back | Hit::More | Hit::Item(_) | Hit::Key(_) | Hit::Brief(_) => {
                vec![Span::from("System")]
            }
        });
        let y = area
            .y
            .saturating_add(u16::try_from(lines.len()).unwrap_or(u16::MAX));
        let w = u16::try_from(spans.iter().map(Span::width).sum::<usize>()).unwrap_or(u16::MAX);
        if y < area.bottom() {
            hits.push((Rect::new(area.x, y, w.min(area.width), 1), hit));
        }
        lines.push(Line::from(spans));
    }
    drop(hits);
    frame.render_widget(Paragraph::new(lines), area);
}

/// The System view: usage, disk, the watcher, the sous-chefs and kitchn's
/// version.
pub(super) fn draw_system(app: &App, frame: &mut Frame, area: Rect) {
    let area = look::inset(area, 1);
    let Some(snap) = &app.snap else {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled("reading…", quiet()))),
            area,
        );
        return;
    };
    frame.render_widget(
        Paragraph::new(system_lines(
            snap,
            usize::from(area.width),
            app.zone,
            &crate::util::now_utc(),
        )),
        area,
    );
}

/// The load and what waits for room.
fn load_lines(snap: &Snapshot, room: usize) -> Vec<Line<'static>> {
    let label = |t: &str| Span::styled(format!("{t:<10}"), quiet());
    let mut out = Vec::new();
    let load = match snap.load {
        Some(s) if s.over(snap.load_threshold) => Span::from(format!(
            "{} · over {}",
            s.short(),
            crate::load::per_core(u32::from(snap.load_threshold))
        ))
        .fg(WARN)
        .bold(),
        Some(s) if s.memory == crate::load::Pressure::Critical => {
            Span::from(s.short()).fg(WARN).bold()
        }
        Some(s) => Span::from(s.short()),
        None => Span::styled("—", quiet()),
    };
    out.push(Line::from(vec![label("load"), load]));
    if !snap.queue.is_empty() {
        out.push(Line::from(vec![
            label("queue"),
            Span::from(format!("{} waiting for room", snap.queue.len())).fg(WARN),
        ]));
        for q in &snap.queue {
            for (i, l) in look::wrapped(q, room.saturating_sub(10))
                .into_iter()
                .enumerate()
            {
                let indent = if i == 0 { "" } else { "  " };
                out.push(Line::from(vec![
                    label(""),
                    Span::styled(format!("{indent}{l}"), quiet()),
                ]));
            }
        }
    }
    out
}

/// The System view's lines in `room` columns, at `now` (ISO UTC).
pub(super) fn system_lines(
    snap: &Snapshot,
    room: usize,
    zone: crate::usage::Zone,
    now: &str,
) -> Vec<Line<'static>> {
    let heading = |t: &str| Line::from(Span::from(t.to_owned()).bold());
    let label = |t: &str| Span::styled(format!("{t:<10}"), quiet());
    let mut lines = vec![heading("Usage")];
    lines.extend(crate::usage::panel(&snap.usage, room, zone));
    lines.push(Line::default());
    let disk = match snap.disk {
        Some(d) => {
            let text = format!("{} of {}", d.free_text(), size(d.total));
            if d.low() {
                Span::from(format!("{text} · under 10%")).fg(WARN).bold()
            } else {
                Span::from(text)
            }
        }
        None => Span::styled("—", quiet()),
    };
    lines.push(Line::from(vec![label("disk"), disk]));
    lines.extend(load_lines(snap, room));
    for paused in &snap.github {
        for (i, l) in look::wrapped(paused, room.saturating_sub(10))
            .into_iter()
            .enumerate()
        {
            lines.push(Line::from(vec![
                label(if i == 0 { "github" } else { "" }),
                Span::from(l).fg(WARN),
            ]));
        }
    }
    match &snap.watcher {
        Some(crate::watch::Watcher::Running { pid, since }) => {
            lines.push(Line::from(vec![
                label("watcher"),
                Span::from(format!("● running · pid {pid}")).fg(GOOD),
            ]));
            lines.push(Line::from(vec![
                label(""),
                Span::styled(
                    format!("since {}", since.as_deref().unwrap_or("—")),
                    quiet(),
                ),
            ]));
        }
        Some(crate::watch::Watcher::Unknown { pid }) => lines.push(Line::from(vec![
            label("watcher"),
            Span::from(format!("? unknown · pid {pid} cannot be read")).fg(WARN),
        ])),
        None => lines.push(Line::from(vec![
            label("watcher"),
            Span::from("○ not running").fg(BAD),
        ])),
    }
    if snap.sous.is_empty() {
        lines.push(Line::from(vec![
            label("sous-chef"),
            Span::styled("—", quiet()),
        ]));
    }
    for (i, s) in snap.sous.iter().enumerate() {
        // Unknown when its pane's program has not said it is the agent:
        // kitchn does nothing to it then.
        let state = match (s.read, s.alive) {
            (false, _) => Span::styled(format!("… {}", s.name), quiet()),
            (true, Some(true)) => Span::from(format!("● {} running", s.name)).fg(GOOD),
            (true, Some(false)) => Span::from(format!("○ {} not running", s.name)).fg(BAD),
            (true, None) => Span::from(format!("? {} unknown", s.name)).fg(WARN),
        };
        let mut row = vec![label(if i == 0 { "sous-chef" } else { "" }), state];
        if s.fresh {
            row.push(Span::styled(" · started fresh", quiet()));
        }
        if let Some(c) = &s.context {
            row.push(Span::styled(format!(" · context {}", c.said()), quiet()));
        }
        lines.push(Line::from(row));
    }
    lines.push(Line::from(vec![
        label("kitchn"),
        Span::from(env!("CARGO_PKG_VERSION")),
    ]));
    if !snap.desk.is_empty() {
        lines.push(Line::default());
        lines.push(heading("Review queue"));
        for entry in &snap.desk {
            lines.extend(look::wrapped(entry, room).into_iter().map(Line::from));
        }
    }
    lines.push(Line::default());
    lines.push(heading("Watcher events"));
    if snap.events.is_empty() {
        lines.push(Line::from(Span::styled("—", quiet())));
    }
    lines.extend(event_lines(&snap.events, now, room));
    lines
}

/// The watcher's events (watch.log lines: time, level, text) in `room`
/// columns: how long ago, then the text in its level's colour, wrapped
/// under itself; watch.log keeps the full time. A line not in that shape
/// shows whole.
fn event_lines(events: &[String], now: &str, room: usize) -> Vec<Line<'static>> {
    let parsed: Vec<(String, &str, &str)> = events
        .iter()
        .map(|e| {
            let mut parts = e.splitn(3, ' ');
            match (parts.next(), parts.next(), parts.next()) {
                (Some(at), Some(level), Some(text)) if crate::util::unix_from_utc(at).is_some() => {
                    (format!("{} ago", look::age(at, now)), level, text)
                }
                _ => (String::new(), "info", e.as_str()),
            }
        })
        .collect();
    let when_w = parsed
        .iter()
        .map(|(w, _, _)| look::width(w))
        .max()
        .unwrap_or(0);
    let gap = if when_w == 0 { 0 } else { 2 };
    // Too narrow for the time beside the text: the text alone.
    let (when_w, gap) = if when_w + gap + 10 > room {
        (0, 0)
    } else {
        (when_w, gap)
    };
    let hang = " ".repeat(when_w + gap);
    let mut lines = Vec::new();
    for (when, level, text) in parsed {
        let colour = match level {
            "warn" => Some(WARN),
            "error" => Some(BAD),
            _ => None,
        };
        let rows = super::brief::words(text, "", room.saturating_sub(when_w + gap).max(1));
        for (i, row) in rows.into_iter().enumerate() {
            let lead = if i > 0 || when_w == 0 {
                Span::raw(hang.clone())
            } else {
                Span::styled(format!("{when:>when_w$}{}", " ".repeat(gap)), quiet())
            };
            let body = match colour {
                Some(c) => Span::from(row).fg(c),
                None => Span::from(row),
            };
            lines.push(Line::from(vec![lead, body]));
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(lines: &[Line<'_>]) -> Vec<String> {
        lines.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn events_say_how_long_ago_and_wrap_under_their_text() {
        let now = "2026-12-21T15:00:00Z";
        let events = vec![
            "2026-12-21T14:58:00Z info kitchn: cook #37 done".to_owned(),
            "2026-12-21T12:00:00Z warn tab not marked unread: kitchn: cannot mark tabs unread in any Rex app".to_owned(),
        ];
        let got = text(&event_lines(&events, now, 40));
        assert_eq!(
            got,
            [
                "2m ago  kitchn: cook #37 done",
                "3h ago  tab not marked unread: kitchn:",
                "        cannot mark tabs unread in any",
                "        Rex app",
            ]
        );
        // A warning is in the warning colour, its time quiet.
        let lines = event_lines(&events, now, 40);
        let warn = lines
            .get(1)
            .and_then(|l| l.spans.get(1))
            .and_then(|s| s.style.fg);
        assert_eq!(warn, Some(WARN));
        // The full time stays out of the view.
        assert!(got.iter().all(|l| !l.contains("2026-")));
    }

    #[test]
    fn an_event_not_in_shape_shows_whole_and_a_tiny_pane_drops_the_time() {
        let now = "2026-12-21T15:00:00Z";
        let odd = vec!["just words".to_owned()];
        assert_eq!(text(&event_lines(&odd, now, 40)), ["just words"]);
        assert_eq!(event_lines(&[], now, 40), [] as [Line<'_>; 0]);
        let one = vec!["2026-12-21T14:58:00Z info done and dusted".to_owned()];
        assert_eq!(text(&event_lines(&one, now, 12)), ["done and", "dusted"]);
    }

    #[test]
    fn a_sous_chef_kitchn_cannot_identify_shows_as_unknown() {
        let row = |name: &str, alive| super::super::SousRow {
            name: name.into(),
            alive,
            read: true,
            block: None,
            fresh: false,
            context: None,
        };
        let snap = Snapshot {
            sous: vec![
                row("eu", Some(true)),
                row("shop", None),
                row("cafe", Some(false)),
            ],
            ..Snapshot::default()
        };
        assert_eq!(sous_label(&snap, true), "● eu ? shop ○ cafe");
        assert_eq!(sous_label(&snap, false), "●?○ sous-chefs");
        let one = Snapshot {
            sous: vec![row("shop", None)],
            ..Snapshot::default()
        };
        assert_eq!(sous_label(&one, false), "? sous-chef");
        // Not asked yet is neither: it is being read.
        let unread = Snapshot {
            sous: vec![super::super::SousRow {
                read: false,
                ..row("eu", None)
            }],
            ..Snapshot::default()
        };
        assert_eq!(sous_label(&unread, false), "… sous-chef");
        // Its context, when Claude reported it.
        let mut full = row("shop", Some(true));
        full.context = Some(crate::refresh::SousContext {
            tokens: Some(120_000),
            size: Some(200_000),
            percent: Some(61.6),
            at: None,
        });
        let one = Snapshot {
            sous: vec![full],
            ..Snapshot::default()
        };
        assert_eq!(sous_label(&one, false), "● sous-chef 62%");
        let text: String =
            system_lines(&one, 80, crate::usage::Zone::utc(), "2026-12-21T15:00:00Z")
                .iter()
                .map(std::string::ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n");
        assert!(
            text.contains("● shop running · context 62% of 200k"),
            "{text}"
        );
    }
}
