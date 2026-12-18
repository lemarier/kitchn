//! Direction B, "the ticket rail": a one-line header, then two panes: a
//! list on the left grouped by lane with counts, one line per item with a
//! coloured glyph, and the selected item's whole story on the right. The
//! last action's message has its own line above the keys.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Stylize;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};

use super::look::{
    self, ACCENT, ASK, BUSY, GOOD, Key, Lane, age, cut, marker, place, quiet, reference, spread,
    title,
};
use super::preview::{Item, Preview, SECTIONS};
use super::{Screen, TaskRow};
use crate::board_memory::Row;

/// Draws the rail.
pub(super) fn draw(p: &Preview, frame: &mut Frame) {
    let [head, body, status, keys] = Layout::vertical([
        Constraint::Length(2),
        Constraint::Min(5),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(frame.area());
    draw_head(p, frame, head);
    let list_w = (body.width * 2 / 5).clamp(40, 64);
    let [list, detail] =
        Layout::horizontal([Constraint::Length(list_w), Constraint::Min(20)]).areas(body);
    let list = Rect {
        x: list.x.saturating_add(1),
        width: list.width.saturating_sub(2),
        ..list
    };
    let pane = Rect {
        x: detail.x.saturating_add(2),
        width: detail.width.saturating_sub(3),
        ..detail
    };
    let now = crate::util::now_utc();
    let bar = match p.screen {
        Screen::Issues => issues(p, frame, list, pane),
        Screen::Questions => questions(p, frame, list, pane, &now),
        Screen::Memory => memory(p, frame, list, pane, &now),
        Screen::Setup => {
            let room = usize::from(body.width.saturating_sub(4));
            frame.render_widget(
                Paragraph::new(look::setup_lines(p.demo, super::demo::PROJECT, room)),
                Rect {
                    x: body.x.saturating_add(2),
                    width: body.width.saturating_sub(4),
                    ..body
                },
            );
            vec![
                Key("↑↓", "move"),
                Key("⏎", "edit"),
                Key("←→", "agent"),
                Key("⌃s", "save"),
                Key("esc", "discard"),
            ]
        }
        Screen::Empty => {
            let ready = p.issues().0.iter().filter(|r| r.ready).count();
            frame.render_widget(
                Paragraph::new(look::empty_lines(ready)),
                Rect {
                    x: body.x.saturating_add(2),
                    ..body
                },
            );
            vec![Key("n", "new cook"), Key("2", "issues")]
        }
        Screen::Cooking | Screen::NeedsYou | Screen::All | Screen::Detail | Screen::AllProjects => {
            tasks(p, frame, list, pane, &now)
        }
    };
    if !matches!(p.screen, Screen::Setup | Screen::Empty) {
        frame.render_widget(
            Block::default()
                .borders(Borders::LEFT)
                .border_style(quiet()),
            Rect {
                x: detail.x,
                width: 1,
                ..detail
            },
        );
    }
    let mut status_line = look::status_line(p.message.as_deref());
    status_line.spans.insert(0, Span::raw(" "));
    frame.render_widget(Paragraph::new(status_line), status);
    let mut bar = bar;
    bar.extend([Key("⇥", "views"), Key("q", "quit")]);
    let mut line = look::key_bar(&bar, usize::from(keys.width).saturating_sub(1));
    line.spans.insert(0, Span::raw(" "));
    frame.render_widget(Paragraph::new(line), keys);
}

/// The board's name and its views, each with the count that matters there.
fn views(p: &Preview) -> Vec<Span<'static>> {
    let snap = p.snap();
    let (issues, _) = p.issues();
    let counts = [
        (p.needs_you(), ASK),
        (issues.iter().filter(|r| r.ready).count(), GOOD),
        (snap.questions.len(), ASK),
        (0, ASK),
        (0, ACCENT),
    ];
    let mut left = vec![
        Span::from(" kitchn ").bold(),
        Span::from(p.title()).fg(ACCENT).bold(),
        Span::raw("   "),
    ];
    for (i, ((_, name), (n, color))) in SECTIONS.iter().zip(counts).enumerate() {
        let name = if i == 0 { "Tasks" } else { name };
        let on = p.section() == i;
        let label = Span::from(format!(" {name} "));
        left.push(if on {
            label.fg(ACCENT).bold().underlined()
        } else {
            label
        });
        if n > 0 {
            left.push(Span::from(format!("{n} ")).fg(color).bold());
        } else if i != 3 {
            left.push(Span::raw(" "));
        }
        if i == 3 {
            // Facts kept, then proposals waiting: never only the proposals.
            left.push(Span::styled(p.demo.facts().to_string(), quiet()));
            if !p.demo.proposals.is_empty() {
                left.push(
                    Span::from(format!("+{}", p.demo.proposals.len()))
                        .fg(ASK)
                        .bold(),
                );
            }
            left.push(Span::raw(" "));
        }
    }
    left
}

/// One line: the board, the views with their counts, then the sous-chefs,
/// usage at its tightest, disk and the read's age, against the right edge.
fn draw_head(p: &Preview, frame: &mut Frame, area: Rect) {
    let snap = p.snap();
    let left = views(p);
    let width = usize::from(area.width);
    let left_w: usize = left.iter().map(Span::width).sum();
    // The most that fits: names, then dots, for the sous-chefs; the read's
    // age, then disk alone.
    let named: String = snap
        .sous
        .iter()
        .map(|s| {
            let fresh = if s.fresh { " fresh" } else { "" };
            format!("{} {}{fresh}", if s.alive { "●" } else { "○" }, s.name)
        })
        .collect::<Vec<_>>()
        .join(" ");
    let dots: String = snap
        .sous
        .iter()
        .map(|s| if s.alive { "●" } else { "○" })
        .collect();
    let usage = tight_usage(snap);
    let usage_w: usize = usage.iter().map(Span::width).sum();
    let unreadable = if snap.errors.is_empty() {
        String::new()
    } else {
        format!("  {} unreadable", snap.errors.len())
    };
    let options = [
        (
            named.clone(),
            format!("{unreadable}   {} free · read 0s ago ", snap.free),
        ),
        (named, format!("{unreadable}  {} free ", snap.free)),
        (
            format!("sous {dots}"),
            format!("{unreadable}  {} ", snap.free),
        ),
    ];
    let (sous, tail) = options
        .iter()
        .find(|(s, t)| left_w + look::width(s) + 3 + usage_w + look::width(t) <= width)
        .or(options.last())
        .cloned()
        .unwrap_or_default();
    let room = width.saturating_sub(left_w + look::width(&sous) + look::width(&tail) + 4);
    let full = crate::usage::line(
        &snap.usage,
        u16::try_from(room).unwrap_or(0),
        crate::usage::Zone::utc(),
    );
    let mut right = vec![Span::from(sous).fg(GOOD), Span::raw("   ")];
    if full.width() <= room && full.width() > usage_w {
        right.extend(full.spans);
    } else {
        right.extend(usage);
    }
    right.push(Span::styled(tail, quiet()));
    frame.render_widget(
        Paragraph::new(spread(left, right, usize::from(area.width))).block(
            Block::default()
                .borders(Borders::BOTTOM)
                .border_style(quiet()),
        ),
        area,
    );
}

/// The task list beside the selected task's detail.
fn tasks(p: &Preview, frame: &mut Frame, list: Rect, pane: Rect, now: &str) -> Vec<Key> {
    let room = usize::from(list.width);
    let mut lines = Vec::new();
    let mut index = 0;
    let mut selected_line = 0;
    for (lane, items) in p.lanes() {
        let color = match lane {
            Lane::NeedsYou => ASK,
            Lane::Working => BUSY,
            Lane::Settled => GOOD,
        };
        if !lines.is_empty() {
            lines.push(Line::default());
        }
        lines.push(spread(
            vec![Span::from(lane.title()).fg(color).bold()],
            vec![Span::from(items.len().to_string()).fg(color)],
            room,
        ));
        if items.is_empty() {
            lines.push(Line::from(Span::styled("  nothing here", quiet())));
        }
        for item in items {
            let on = index == p.selected;
            if on {
                selected_line = lines.len();
            }
            lines.push(list_line(&item, on, p.all_projects(), now, room));
            index += 1;
        }
    }
    if p.show != look::Show::Everything {
        let n = p.count(Lane::Settled);
        lines.push(Line::default());
        lines.push(spread(
            vec![
                Span::styled("SETTLED", quiet().bold()),
                Span::from("  f").fg(ACCENT),
                Span::styled(" shows", quiet()),
            ],
            vec![Span::styled(n.to_string(), quiet())],
            room,
        ));
    }
    let skip = selected_line.saturating_sub(usize::from(list.height).saturating_sub(2));
    frame.render_widget(
        Paragraph::new(lines.into_iter().skip(skip).collect::<Vec<_>>()),
        Rect {
            y: list.y.saturating_add(1),
            height: list.height.saturating_sub(1),
            ..list
        },
    );
    let pane_room = usize::from(pane.width);
    let (lines, mut keys) = match p.current() {
        Some(Item::Task(r)) => (
            look::detail(
                r,
                p.demo.extra.get(&r.id),
                &p.questions_of(&r.id),
                now,
                pane_room,
            ),
            look::task_keys(r),
        ),
        Some(Item::Question(q)) => (look::question(q, now, pane_room), vec![Key("⏎", "answer")]),
        None => (
            vec![Line::from(Span::styled("Nothing selected.", quiet()))],
            Vec::new(),
        ),
    };
    frame.render_widget(
        Paragraph::new(lines),
        Rect {
            y: pane.y.saturating_add(1),
            height: pane.height.saturating_sub(1),
            ..pane
        },
    );
    keys.retain(|k| k.0 != "⏎" || matches!(p.current(), Some(Item::Question(_))));
    keys.extend([
        Key("j/k", "move"),
        Key("n", "new cook"),
        Key("f", "filter"),
        Key("/", "search"),
    ]);
    keys
}

/// One item of the list: glyph, reference, title, age.
fn list_line(item: &Item, on: bool, all: bool, now: &str, room: usize) -> Line<'static> {
    let (glyph, color, label, at) = match item {
        Item::Question(q) => (
            "?",
            ASK,
            format!("Q{}  {}", q.n, q.text),
            q.asked_at.clone(),
        ),
        Item::Task(r) => {
            let pl = place(r);
            (
                pl.glyph,
                pl.color,
                label(r, all),
                r.heard.clone().unwrap_or_default(),
            )
        }
    };
    let text = Span::from(label);
    spread(
        vec![
            marker(on),
            Span::from(format!("{glyph} ")).fg(color).bold(),
            if on { text.fg(ACCENT).bold() } else { text },
        ],
        vec![Span::styled(format!("{:>4}", age(&at, now)), quiet())],
        room,
    )
}

/// A task in the list: project, reference, title.
fn label(r: &TaskRow, all: bool) -> String {
    let project = if all {
        format!("{} ", r.repo)
    } else {
        String::new()
    };
    match reference(r) {
        Some(n) => format!("{project}{n:<5} {}", title(r)),
        None => format!("{project}{}", title(r)),
    }
}

/// The issue list beside the selected issue.
fn issues(p: &Preview, frame: &mut Frame, list: Rect, pane: Rect) -> Vec<Key> {
    let (rows, errors) = p.issues();
    let room = usize::from(list.width);
    let mut lines = vec![Line::default()];
    for l in look::issue_lines(&rows, &errors, p.selected, room, false) {
        lines.push(l);
    }
    frame.render_widget(Paragraph::new(lines), list);
    let Some(r) = rows.get(p.selected) else {
        return vec![Key("r", "refresh")];
    };
    let pane_room = usize::from(pane.width);
    let mut detail = vec![Line::default()];
    detail.push(Line::from(vec![
        Span::from(format!("#{}  ", r.number)).fg(ACCENT).bold(),
        Span::from(cut(&r.title, pane_room.saturating_sub(7))).bold(),
    ]));
    detail.push(Line::default());
    let (state, color) = if r.ready {
        ("ready to cook", GOOD)
    } else {
        ("waiting", ASK)
    };
    detail.push(Line::from(vec![
        Span::styled(format!("{:<10}", "state"), quiet()),
        Span::from(state).fg(color).bold(),
    ]));
    detail.push(Line::from(vec![
        Span::styled(format!("{:<10}", "why"), quiet()),
        Span::from(r.why.clone()),
    ]));
    detail.push(Line::default());
    detail.push(Line::from(if r.ready {
        vec![
            Span::from("⏎").fg(ACCENT).bold(),
            Span::styled(format!(" starts a cook on #{}", r.number), quiet()),
        ]
    } else {
        vec![Span::styled(
            "Nothing to do here until it is unblocked.",
            quiet(),
        )]
    }));
    frame.render_widget(Paragraph::new(detail), pane);
    let mut keys = if r.ready {
        vec![Key("⏎", "cook it")]
    } else {
        Vec::new()
    };
    keys.extend([Key("j/k", "move"), Key("r", "refresh")]);
    keys
}

/// The open questions beside the selected one in full.
fn questions(p: &Preview, frame: &mut Frame, list: Rect, pane: Rect, now: &str) -> Vec<Key> {
    let room = usize::from(list.width);
    let open = &p.snap().questions;
    let mut lines = vec![
        Line::default(),
        spread(
            vec![Span::from("WAITING").fg(ASK).bold()],
            vec![Span::from(open.len().to_string()).fg(ASK)],
            room,
        ),
    ];
    for (i, q) in open.iter().enumerate() {
        let on = i == p.selected;
        let to = if q.task.ends_with("-sous") {
            "you"
        } else {
            "sous"
        };
        let who = Span::from(format!("Q{} {}", q.n, q.who));
        lines.push(spread(
            vec![
                marker(on),
                Span::from("? ").fg(ASK).bold(),
                if on { who.fg(ACCENT).bold() } else { who },
            ],
            vec![Span::styled(
                format!("→ {to} {:>4}", age(&q.asked_at, now)),
                quiet(),
            )],
            room,
        ));
        lines.push(Line::from(vec![
            Span::raw("    "),
            Span::styled(cut(&q.text, room.saturating_sub(4)), quiet()),
        ]));
    }
    lines.push(Line::default());
    lines.push(spread(
        vec![
            Span::styled("ANSWERED", quiet().bold()),
            Span::from("  ⌃a").fg(ACCENT),
            Span::styled(" shows", quiet()),
        ],
        vec![Span::styled(p.snap().answered.len().to_string(), quiet())],
        room,
    ));
    frame.render_widget(Paragraph::new(lines), list);
    if let Some(q) = open.get(p.selected) {
        let mut detail = vec![Line::default()];
        detail.extend(look::question(q, now, usize::from(pane.width)));
        frame.render_widget(Paragraph::new(detail), pane);
    }
    vec![
        Key("⏎", "send"),
        Key("↑↓", "option"),
        Key("←→", "question"),
        Key("o", "its terminal"),
        Key("⌃a", "answered"),
    ]
}

/// Proposals and files beside what the selected one holds.
fn memory(p: &Preview, frame: &mut Frame, list: Rect, pane: Rect, now: &str) -> Vec<Key> {
    let rows = p.memory();
    let room = usize::from(list.width);
    // The list: proposals, then files; entries show on the right.
    let picks: Vec<&Row> = rows
        .iter()
        .filter(|r| matches!(r, Row::Proposal(_)))
        .chain(rows.iter().filter(|r| matches!(r, Row::File { .. })))
        .collect();
    let entries = |file: kitchn_core::MemoryFile| -> Vec<&String> {
        rows.iter()
            .filter_map(|r| match r {
                Row::Entry { file: f, line } if *f == file => Some(line),
                Row::Entry { .. } | Row::File { .. } | Row::Proposals(_) | Row::Proposal(_) => None,
            })
            .collect()
    };
    let proposals = picks
        .iter()
        .filter(|r| matches!(r, Row::Proposal(_)))
        .count();
    let facts: usize = rows
        .iter()
        .filter(|r| matches!(r, Row::Entry { .. }))
        .count();
    let mut lines = vec![
        Line::default(),
        spread(
            vec![Span::from("TO REVIEW").fg(ASK).bold()],
            vec![Span::from(proposals.to_string()).fg(ASK)],
            room,
        ),
    ];
    for (i, r) in picks.iter().enumerate() {
        let on = i == p.selected;
        match r {
            Row::Proposal(pr) => {
                let text = Span::from(pr.text.as_str().to_owned());
                lines.push(spread(
                    vec![
                        marker(on),
                        Span::from("+ ").fg(ASK).bold(),
                        if on { text.fg(ACCENT).bold() } else { text },
                    ],
                    vec![Span::styled(format!("{:>4}", age(&pr.at, now)), quiet())],
                    room,
                ));
            }
            Row::File { file, bytes, over } => {
                if i == proposals {
                    lines.push(Line::default());
                    lines.push(spread(
                        vec![Span::from("FACTS").fg(ACCENT).bold()],
                        vec![Span::from(facts.to_string()).fg(ACCENT)],
                        room,
                    ));
                }
                let n = entries(*file).len();
                let name = Span::from(format!("{:<14}", file.file_name()));
                let size = format!("{n:>3} · {bytes:>4} B");
                lines.push(spread(
                    vec![
                        marker(on),
                        if n == 0 {
                            Span::styled(format!("  {}", name.content), quiet())
                        } else if on {
                            Span::from(format!("  {}", name.content)).fg(ACCENT).bold()
                        } else {
                            Span::from(format!("  {}", name.content))
                        },
                    ],
                    vec![if *over {
                        Span::from(size).fg(look::BAD).bold()
                    } else {
                        Span::styled(size, quiet())
                    }],
                    room,
                ));
            }
            Row::Entry { .. } | Row::Proposals(_) => {}
        }
    }
    frame.render_widget(Paragraph::new(lines), list);
    let (detail, keys) = memory_detail(&rows, picks.get(p.selected).copied(), now, pane);
    frame.render_widget(Paragraph::new(detail), pane);
    keys
}

/// What the selected proposal or file holds, and the keys that act on it.
fn memory_detail(
    rows: &[Row],
    pick: Option<&Row>,
    now: &str,
    pane: Rect,
) -> (Vec<Line<'static>>, Vec<Key>) {
    let entries = |file: kitchn_core::MemoryFile| -> Vec<&String> {
        rows.iter()
            .filter_map(|r| match r {
                Row::Entry { file: f, line } if *f == file => Some(line),
                Row::Entry { .. } | Row::File { .. } | Row::Proposals(_) | Row::Proposal(_) => None,
            })
            .collect()
    };
    let pane_room = usize::from(pane.width);
    let mut detail = vec![Line::default()];
    let keys = match pick {
        Some(Row::Proposal(pr)) => {
            detail.push(Line::from(Span::from("Proposed fact").fg(ASK).bold()));
            detail.push(Line::default());
            detail.extend(
                look::wrapped(pr.text.as_str(), pane_room)
                    .into_iter()
                    .map(Line::from),
            );
            detail.push(Line::default());
            for (k, v) in [
                ("goes in", pr.role.file_name().to_owned()),
                ("from", format!("{} ({})", pr.task, pr.by_role)),
                ("proposed", format!("{} ago", age(&pr.at, now))),
            ] {
                detail.push(Line::from(vec![
                    Span::styled(format!("{k:<10}"), quiet()),
                    Span::from(v),
                ]));
            }
            vec![
                Key("⏎", "accept"),
                Key("d", "reject"),
                Key("e", "edit file"),
            ]
        }
        Some(Row::File { file, bytes, .. }) => {
            detail.push(spread(
                vec![Span::from(file.file_name()).bold()],
                vec![Span::styled(
                    format!("{bytes} / {} B", super::demo::CAP),
                    quiet(),
                )],
                pane_room,
            ));
            detail.push(Line::default());
            let list = entries(*file);
            if list.is_empty() {
                detail.push(Line::from(Span::styled(
                    "Empty. Facts land here when you accept a proposal for this role.",
                    quiet(),
                )));
            }
            for line in list {
                let body = line.trim_start_matches("- ");
                let (source, text) = body.split_once("): ").unwrap_or(("", body));
                detail.push(spread(
                    vec![Span::from(format!("• {text}"))],
                    vec![Span::styled(source.replace(" (", " · "), quiet())],
                    pane_room,
                ));
            }
            vec![Key("e", "edit file"), Key("d", "delete a fact")]
        }
        Some(Row::Entry { .. } | Row::Proposals(_)) | None => Vec::new(),
    };
    (detail, keys)
}

/// Each agent's tightest window, its percent alone: `claude 87%  codex 96%`.
fn tight_usage(snap: &super::Snapshot) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    for r in &snap.usage {
        let used = r.windows.iter().map(|w| w.used_percent).fold(0.0, f64::max);
        let color = if used >= 95.0 {
            look::BAD
        } else if used >= 80.0 {
            ASK
        } else {
            ratatui::style::Color::Reset
        };
        spans.push(Span::styled(format!("{} ", r.provider), quiet()));
        spans.push(Span::from(format!("{used:.0}%  ")).fg(color).bold());
    }
    spans
}
