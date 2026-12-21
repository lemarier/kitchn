//! The System view (usage, disk, the watcher, the sous-chefs, kitchn's
//! version) and, on a phone, the More page that holds the views the tab
//! row has no room for.

use std::path::Path;
use std::process::Command;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Stylize;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use super::look::{self, ACCENT, BAD, GOOD, quiet};
use super::{App, Hit, Snapshot, View};
use crate::palette::WARN;

/// The disk kitchn's home is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Disk {
    /// Free bytes.
    pub(super) free: u64,
    /// Its size in bytes.
    pub(super) total: u64,
}

impl Disk {
    /// The disk under `dir`, from `df -kP`; `None` when it cannot be read.
    pub(super) fn of(dir: &Path) -> Option<Self> {
        let out = Command::new("df").arg("-kP").arg(dir).output().ok()?;
        Self::parse(&String::from_utf8_lossy(&out.stdout))
    }

    /// `df -kP`'s output: its second line's size and available 1024-byte
    /// blocks.
    fn parse(text: &str) -> Option<Self> {
        let fields: Vec<&str> = text.lines().nth(1)?.split_whitespace().collect();
        let blocks =
            |i: usize| -> Option<u64> { fields.get(i)?.parse::<u64>().ok()?.checked_mul(1024) };
        Some(Self {
            total: blocks(1)?,
            free: blocks(3)?,
        })
    }

    /// Under a tenth of it is free.
    pub(super) fn low(self) -> bool {
        self.free.saturating_mul(10) < self.total
    }

    /// "182 GB free".
    pub(super) fn free_text(self) -> String {
        format!("{} free", size(self.free))
    }
}

/// Bytes in decimal units: "182 GB", "9.4 GB", "850 MB".
pub(super) fn size(bytes: u64) -> String {
    const GB: u64 = 1_000_000_000;
    if bytes >= 10 * GB {
        format!("{} GB", bytes / GB)
    } else if bytes >= GB {
        let tenths = bytes / (GB / 10);
        format!("{}.{} GB", tenths / 10, tenths % 10)
    } else {
        format!("{} MB", bytes / 1_000_000)
    }
}

/// How the sous-chefs show in a header: "● sous-chef" for one, by name for
/// several when `named`, else their dots and "sous-chefs".
pub(super) fn sous_label(snap: &Snapshot, named: bool) -> String {
    let dot = super::rail::sous_dot;
    let fresh = |f| if f { " fresh" } else { "" };
    match snap.sous.as_slice() {
        [] => String::new(),
        [one] => format!("{} sous-chef{}", dot(one.alive), fresh(one.fresh)),
        many if named => many
            .iter()
            .map(|s| format!("{} {}{}", dot(s.alive), s.name, fresh(s.fresh)))
            .collect::<Vec<_>>()
            .join(" "),
        many => format!(
            "{} sous-chefs",
            many.iter().map(|s| dot(s.alive)).collect::<String>()
        ),
    }
}

/// How many of the watcher's events the System view shows.
pub(super) const EVENTS: usize = 20;

/// The More page's entries, in order: the views the phone's tab row
/// leaves out, then System.
pub(super) const MORE: [Hit; 4] = [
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
            Hit::System | Hit::Back | Hit::More | Hit::Item(_) | Hit::Key(_) => {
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
        Paragraph::new(system_lines(snap, usize::from(area.width), app.zone)),
        area,
    );
}

/// The System view's lines in `room` columns.
pub(super) fn system_lines(
    snap: &Snapshot,
    room: usize,
    zone: crate::usage::Zone,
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
    match &snap.watcher {
        Some(w) => {
            lines.push(Line::from(vec![
                label("watcher"),
                Span::from(format!("● running · pid {}", w.pid)).fg(GOOD),
            ]));
            lines.push(Line::from(vec![
                label(""),
                Span::styled(
                    format!("since {}", w.since.as_deref().unwrap_or("—")),
                    quiet(),
                ),
            ]));
        }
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
        let state = match s.alive {
            Some(true) => Span::from(format!("● {} running", s.name)).fg(GOOD),
            Some(false) => Span::from(format!("○ {} not running", s.name)).fg(BAD),
            None => Span::from(format!("? {} unknown", s.name)).fg(WARN),
        };
        let mut row = vec![label(if i == 0 { "sous-chef" } else { "" }), state];
        if s.fresh {
            row.push(Span::styled(" · started fresh", quiet()));
        }
        lines.push(Line::from(row));
    }
    lines.push(Line::from(vec![
        label("kitchn"),
        Span::from(env!("CARGO_PKG_VERSION")),
    ]));
    lines.push(Line::default());
    lines.push(heading("Watcher events"));
    if snap.events.is_empty() {
        lines.push(Line::from(Span::styled("—", quiet())));
    }
    for event in &snap.events {
        lines.extend(look::wrapped(event, room).into_iter().map(Line::from));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sous_chef_kitchn_cannot_identify_shows_as_unknown() {
        let row = |name: &str, alive| super::super::SousRow {
            name: name.into(),
            alive,
            fresh: false,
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
    }

    #[test]
    fn disk_reads_df_and_flags_under_a_tenth_free() {
        let df = "Filesystem 1024-blocks Used Available Capacity Mounted on\n\
                  /dev/disk3s5 482797652 300000000 177734375 63% /System/Volumes/Data\n";
        let d = Disk::parse(df).unwrap_or_else(|| unreachable!());
        assert_eq!(d.free, 177_734_375 * 1024);
        assert_eq!(d.free_text(), "182 GB free");
        assert!(!d.low());
        let low = Disk {
            free: 9,
            total: 100,
        };
        assert!(low.low());
        assert!(
            !Disk {
                free: 10,
                total: 100
            }
            .low()
        );
        assert_eq!(Disk::parse(""), None);
        assert_eq!(Disk::parse("header\n/dev/x a b c\n"), None);
    }

    #[test]
    fn sizes_are_decimal_with_a_tenth_below_ten_gigabytes() {
        assert_eq!(size(182_000_000_000), "182 GB");
        assert_eq!(size(9_450_000_000), "9.4 GB");
        assert_eq!(size(1_000_000_000), "1.0 GB");
        assert_eq!(size(850_000_000), "850 MB");
        assert_eq!(size(0), "0 MB");
    }
}
