//! Direction A, "the pass": one screen ordered by what needs the owner. A
//! numbered rail on the left; on the right, a strip of what demands action,
//! the working cooks as compact cards, the settled ones folded to a line.
//! Usage and disk sit in a quiet footer; the last action's message has its
//! own line above the keys.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Paragraph};

use super::look::{
    self, ACCENT, ASK, BUSY, GOOD, Key, Lane, Show, age, cut, heading, marker, place, quiet,
    reference, spread, title,
};
use super::preview::{Item, Preview, SECTIONS};
use super::{Screen, TaskRow};

/// The rail's width.
const RAIL: u16 = 20;
/// A working card's narrowest width.
const CARD: u16 = 38;

/// Draws the pass.
pub(super) fn draw(p: &Preview, frame: &mut Frame) {
    let [body, foot, status, keys] = Layout::vertical([
        Constraint::Min(5),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(frame.area());
    let [rail, main] =
        Layout::horizontal([Constraint::Length(RAIL), Constraint::Min(20)]).areas(body);
    draw_rail(p, frame, rail);
    let main = Rect {
        x: main.x.saturating_add(2),
        width: main.width.saturating_sub(3),
        y: main.y.saturating_add(1),
        height: main.height.saturating_sub(1),
    };
    let room = usize::from(main.width);
    let now = crate::util::now_utc();
    let (lines, bar): (Vec<Line>, Vec<Key>) = match p.screen {
        Screen::Detail => detail(p, &now, room),
        Screen::Issues => {
            let (rows, errors) = p.issues();
            let ready = rows.get(p.selected).is_some_and(|r| r.ready);
            let mut bar = vec![];
            if ready {
                bar.push(Key("⏎", "cook it"));
            } else {
                bar.push(Key("⏎", "why it waits"));
            }
            bar.extend([Key("↑↓", "move"), Key("r", "refresh")]);
            (
                look::issue_lines(&rows, &errors, p.selected, room, true),
                bar,
            )
        }
        Screen::Questions => questions(p, &now, room),
        Screen::Memory => {
            let rows = p.memory();
            let (lines, chosen) =
                look::memory_lines(&rows, p.selected, super::demo::CAP, &now, room);
            let bar = match chosen {
                Some(crate::board_memory::Row::Proposal(_)) => {
                    vec![
                        Key("⏎", "accept"),
                        Key("d", "reject"),
                        Key("e", "edit file"),
                    ]
                }
                Some(crate::board_memory::Row::Entry { .. }) => {
                    vec![Key("d", "delete"), Key("e", "edit file")]
                }
                _ => vec![Key("e", "edit file")],
            };
            (lines, bar)
        }
        Screen::Setup => (
            look::setup_lines(p.demo, super::demo::PROJECT, room),
            vec![
                Key("↑↓", "move"),
                Key("⏎", "edit"),
                Key("←→", "agent"),
                Key("⌃s", "save"),
                Key("esc", "discard"),
            ],
        ),
        Screen::Cooking | Screen::NeedsYou | Screen::All | Screen::Empty | Screen::AllProjects => {
            pass(p, frame, main, &now);
            draw_foot(p, frame, foot, status, keys, pass_keys(p));
            return;
        }
    };
    let skip = usize::from(main.height) / 2;
    let skip = p.selected.saturating_sub(skip);
    let skip = if lines.len() > usize::from(main.height) {
        skip
    } else {
        0
    };
    frame.render_widget(
        Paragraph::new(lines.into_iter().skip(skip).collect::<Vec<_>>()),
        main,
    );
    draw_foot(p, frame, foot, status, keys, bar);
}

/// The numbered sections, the current one marked, each with the count that
/// matters there; the sous-chefs below.
fn draw_rail(p: &Preview, frame: &mut Frame, area: Rect) {
    let mut lines = vec![
        Line::default(),
        Line::from(Span::from(" kitchn").bold()),
        Line::from(Span::from(format!(" {}", p.title())).fg(ACCENT).bold()),
        Line::default(),
    ];
    let (issues, _) = p.issues();
    let ready = issues.iter().filter(|r| r.ready).count();
    let open_q = p.snap().questions.len();
    let facts = p.demo.facts();
    let pending = p.demo.proposals.len();
    for (i, (_, name)) in SECTIONS.iter().enumerate() {
        let on = p.section() == i;
        let (count, color) = match i {
            0 => (p.needs_you().to_string(), ASK),
            1 => (ready.to_string(), GOOD),
            2 => (open_q.to_string(), ASK),
            3 if pending > 0 => (format!("{facts}+{pending}"), ASK),
            3 => (facts.to_string(), ACCENT),
            _ => (String::new(), ACCENT),
        };
        let label = format!(" {} {name}", i + 1);
        let pad = usize::from(RAIL).saturating_sub(look::width(&label) + look::width(&count) + 3);
        let name = Span::from(label);
        let mut spans = vec![
            marker(on),
            if on { name.fg(ACCENT).bold() } else { name },
            Span::raw(" ".repeat(pad)),
        ];
        let count = Span::from(count).fg(color);
        spans.push(if on { count.bold() } else { count });
        lines.push(Line::from(spans));
    }
    lines.push(Line::default());
    lines.push(Line::from(Span::styled(" sous-chef", quiet())));
    for s in &p.snap().sous {
        let (dot, color) = if s.alive { ("●", GOOD) } else { ("○", ASK) };
        let fresh = if s.fresh { " fresh" } else { "" };
        lines.push(Line::from(vec![
            Span::from(format!("  {dot} ")).fg(color),
            Span::from(format!("{}{fresh}", s.name)),
        ]));
    }
    if p.section() == 0 {
        lines.push(Line::default());
        lines.push(Line::from(vec![
            Span::from(" f ").fg(ACCENT).bold(),
            Span::styled(p.show.label(), quiet()),
        ]));
    }
    frame.render_widget(
        Paragraph::new(lines).block(
            Block::default()
                .borders(ratatui::widgets::Borders::RIGHT)
                .border_style(quiet()),
        ),
        area,
    );
}

/// The quiet footer (usage, disk, when read), the status line, the keys.
fn draw_foot(p: &Preview, frame: &mut Frame, foot: Rect, status: Rect, keys: Rect, bar: Vec<Key>) {
    let snap = p.snap();
    let mut right = format!("disk {} free · read 0s ago", snap.free);
    if !snap.errors.is_empty() {
        right = format!("{} unreadable · {right}", snap.errors.len());
    }
    let room = usize::from(foot.width).saturating_sub(look::width(&right) + 3);
    let room = u16::try_from(room).unwrap_or(0);
    let usage = crate::usage::line(&snap.usage, room, crate::usage::Zone::utc());
    let mut spans = vec![Span::raw(" ")];
    spans.extend(usage.spans);
    frame.render_widget(
        Paragraph::new(spread(
            spans,
            vec![Span::styled(format!("{right} "), quiet())],
            usize::from(foot.width),
        )),
        foot,
    );
    let mut status_line = look::status_line(p.message.as_deref());
    status_line.spans.insert(0, Span::raw(" "));
    frame.render_widget(Paragraph::new(status_line), status);
    let mut bar = bar;
    bar.extend([Key("1-5", "sections"), Key("q", "quit")]);
    let mut line = look::key_bar(&bar, usize::from(keys.width).saturating_sub(1));
    line.spans.insert(0, Span::raw(" "));
    frame.render_widget(Paragraph::new(line), keys);
}

/// The keys of the pass, for what is selected.
fn pass_keys(p: &Preview) -> Vec<Key> {
    let mut keys = match p.current() {
        Some(Item::Task(r)) => look::task_keys(r),
        Some(Item::Question(_)) => vec![Key("⏎", "answer")],
        None => Vec::new(),
    };
    keys.extend([Key("n", "new cook"), Key("f", "filter"), Key("/", "search")]);
    keys
}

/// A task's name: its reference and title, and its project on the
/// all-projects board.
fn name(r: &TaskRow, all: bool) -> String {
    let project = if all {
        format!("{} ", r.repo)
    } else {
        String::new()
    };
    match reference(r) {
        Some(n) => format!("{project}{n}  {}", title(r)),
        None => format!("{project}{}", title(r)),
    }
}

/// The pass itself: needs you, working cards, settled.
fn pass(p: &Preview, frame: &mut Frame, area: Rect, now: &str) {
    let room = usize::from(area.width);
    let lanes = p.lanes();
    if p.board().tasks.is_empty() && p.needs_you() == 0 {
        let ready = p.issues().0.iter().filter(|r| r.ready).count();
        frame.render_widget(Paragraph::new(look::empty_lines(ready)), area);
        return;
    }
    let mut y = area.y;
    let mut index = 0;
    for (lane, items) in &lanes {
        if y >= area.bottom() {
            break;
        }
        let rest = Rect {
            y,
            height: area.bottom().saturating_sub(y),
            ..area
        };
        let used = match lane {
            Lane::NeedsYou => strip(p, frame, rest, items, index, now),
            Lane::Working => cards(p, frame, rest, items, index, now),
            Lane::Settled => settled(p, frame, rest, items, index, now, room),
        };
        index += items.len();
        y = y.saturating_add(used).saturating_add(1);
    }
    if p.show != Show::Everything {
        let n = p.count(Lane::Settled);
        if n > 0 && y < area.bottom() {
            let shown: Vec<String> = p
                .board()
                .tasks
                .iter()
                .filter(|r| place(r).lane == Lane::Settled)
                .map(|r| {
                    let pl = place(r);
                    format!("{} {}", pl.glyph, cut(&name(r, p.all_projects()), 32))
                })
                .collect();
            let line = Line::from(vec![
                Span::styled(format!("SETTLED  {n}   "), quiet().bold()),
                Span::styled(cut(&shown.join("   "), room.saturating_sub(30)), quiet()),
                Span::from("   f").fg(ACCENT),
                Span::styled(" shows them", quiet()),
            ]);
            frame.render_widget(
                Paragraph::new(line),
                Rect {
                    y,
                    height: 1,
                    ..area
                },
            );
        }
    }
}

/// The needs-you strip: one line each, what it waits on, how long, and
/// the key that acts on it. Returns the rows used.
fn strip(
    p: &Preview,
    frame: &mut Frame,
    area: Rect,
    items: &[Item],
    first: usize,
    now: &str,
) -> u16 {
    let room = usize::from(area.width);
    let mut lines = vec![heading("NEEDS YOU", items.len(), ASK)];
    if items.is_empty() {
        lines.push(Line::from(Span::styled(
            "  nothing: every cook is moving on its own",
            quiet(),
        )));
    }
    for (i, item) in items.iter().enumerate() {
        let on = p.selected == first + i;
        let (glyph, color, who, why, at, key) = match item {
            Item::Question(q) => (
                "?",
                ASK,
                q.who.clone(),
                q.text.clone(),
                q.asked_at.clone(),
                "⏎ answer",
            ),
            Item::Task(r) => {
                let pl = place(r);
                let key = match r.step {
                    Some(crate::board_detail::Stage::Ready) => "p push + PR",
                    _ => "⏎ open",
                };
                (
                    pl.glyph,
                    pl.color,
                    name(r, p.all_projects()),
                    pl.why,
                    r.heard.clone().unwrap_or_default(),
                    key,
                )
            }
        };
        let who_w = (room / 3).clamp(16, 44);
        let who = Span::from(look::fit(&who, who_w));
        lines.push(spread(
            vec![
                marker(on),
                Span::from(format!("{glyph} ")).fg(color).bold(),
                if on {
                    who.fg(ACCENT).bold()
                } else {
                    who.bold()
                },
                Span::raw("  "),
                Span::from(why),
            ],
            vec![
                Span::styled(format!("{:>4}", age(&at, now)), quiet()),
                Span::from(format!("   {key:<11}")).fg(if on { ACCENT } else { color }),
            ],
            room,
        ));
    }
    let h = u16::try_from(lines.len())
        .unwrap_or(u16::MAX)
        .min(area.height);
    frame.render_widget(Paragraph::new(lines), Rect { height: h, ..area });
    h
}

/// The working cooks as cards, in as many columns as fit. Returns the rows
/// used.
fn cards(
    p: &Preview,
    frame: &mut Frame,
    area: Rect,
    items: &[Item],
    first: usize,
    now: &str,
) -> u16 {
    frame.render_widget(
        Paragraph::new(heading("WORKING", items.len(), BUSY)),
        Rect { height: 1, ..area },
    );
    let cols = (area.width / CARD).max(1);
    let card_w = area.width / cols;
    let mut used = 1;
    for (i, item) in items.iter().enumerate() {
        let Item::Task(task) = item else { continue };
        let at = u16::try_from(i).unwrap_or(u16::MAX);
        let (row, col) = (at / cols, at % cols);
        let top = area
            .y
            .saturating_add(1)
            .saturating_add(row.saturating_mul(5));
        if top.saturating_add(5) > area.bottom() {
            break;
        }
        let rect = Rect::new(
            area.x.saturating_add(col.saturating_mul(card_w)),
            top,
            card_w.saturating_sub(1),
            5,
        );
        card(
            task,
            p.selected == first + i,
            p.all_projects(),
            frame,
            rect,
            now,
        );
        used = top.saturating_add(5).saturating_sub(area.y);
    }
    used
}

/// One working cook: name and age, agent and stage with its progress, its
/// latest word.
fn card(r: &TaskRow, on: bool, all: bool, frame: &mut Frame, area: Rect, now: &str) {
    let pl = place(r);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .padding(ratatui::widgets::Padding::horizontal(1))
        .border_style(if on { Style::new().fg(ACCENT) } else { quiet() });
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let room = usize::from(inner.width);
    let heard = r.heard.as_deref().map(|h| age(h, now)).unwrap_or_default();
    let n = Span::from(name(r, all));
    let mut stage = vec![
        Span::from(format!("{} ", pl.glyph)).fg(pl.color),
        Span::from(pl.why.clone()).fg(pl.color),
        Span::styled(format!(" · {}", r.agent), quiet()),
    ];
    if (r.inspection.starts_with("sound") || r.inspection.starts_with("revise"))
        && !pl.why.contains(&r.inspection)
    {
        stage.push(Span::styled(format!(" · {}", r.inspection), quiet()));
    }
    let word = r
        .ping
        .as_ref()
        .map(|(_, t, _)| crate::board_detail::without_tag(t).to_owned())
        .or_else(|| r.outcome.clone())
        .unwrap_or_else(|| "nothing heard yet".into());
    let lines = vec![
        spread(
            vec![if on { n.fg(ACCENT).bold() } else { n.bold() }],
            vec![Span::styled(heard, quiet())],
            room,
        ),
        spread(stage, r.step.map(look::dots).into_iter().collect(), room),
        Line::from(Span::styled(cut(&format!("↳ {word}"), room), quiet())),
    ];
    frame.render_widget(Paragraph::new(lines), inner);
}

/// The settled lane, opened by the filter. Returns the rows used.
fn settled(
    p: &Preview,
    frame: &mut Frame,
    area: Rect,
    items: &[Item],
    first: usize,
    now: &str,
    room: usize,
) -> u16 {
    let mut lines = vec![heading("SETTLED", items.len(), GOOD)];
    for (i, item) in items.iter().enumerate() {
        let Item::Task(r) = item else { continue };
        let pl = place(r);
        let on = p.selected == first + i;
        let n = Span::from(look::fit(
            &name(r, p.all_projects()),
            (room / 3).clamp(16, 44),
        ));
        lines.push(spread(
            vec![
                marker(on),
                Span::from(format!("{} ", pl.glyph)).fg(pl.color),
                if on { n.fg(ACCENT).bold() } else { n },
                Span::styled(format!("  {}", pl.why), quiet()),
            ],
            vec![Span::styled(
                format!(
                    "{:>4}",
                    r.heard.as_deref().map(|h| age(h, now)).unwrap_or_default()
                ),
                quiet(),
            )],
            room,
        ));
    }
    let h = u16::try_from(lines.len())
        .unwrap_or(u16::MAX)
        .min(area.height);
    frame.render_widget(Paragraph::new(lines), Rect { height: h, ..area });
    h
}

/// The selected item opened: a task's whole story, or a question in full.
fn detail(p: &Preview, now: &str, room: usize) -> (Vec<Line<'static>>, Vec<Key>) {
    let mut lines = vec![Line::from(vec![
        Span::from("esc").fg(ACCENT).bold(),
        Span::styled(" back to the pass", quiet()),
    ])];
    lines.push(Line::default());
    match p.current() {
        Some(Item::Task(r)) => {
            let extra = p.demo.extra.get(&r.id);
            lines.extend(look::detail(r, extra, &p.questions_of(&r.id), now, room));
            let mut keys = look::task_keys(r);
            keys.retain(|k| k.0 != "⏎");
            keys.push(Key("esc", "back"));
            (lines, keys)
        }
        Some(Item::Question(q)) => {
            lines.extend(look::question(q, now, room));
            (
                lines,
                vec![Key("⏎", "send"), Key("↑↓", "option"), Key("esc", "back")],
            )
        }
        None => (lines, vec![Key("esc", "back")]),
    }
}

/// The Questions section: one line per open question, the selected one in
/// full below.
fn questions(p: &Preview, now: &str, room: usize) -> (Vec<Line<'static>>, Vec<Key>) {
    let open = &p.snap().questions;
    let mut lines = vec![heading("WAITING FOR AN ANSWER", open.len(), ASK)];
    for (i, q) in open.iter().enumerate() {
        let on = i == p.selected;
        let to = if q.task.ends_with("-sous") {
            "you"
        } else {
            "its sous-chef"
        };
        let who = Span::from(look::fit(&q.who, 20));
        lines.push(spread(
            vec![
                marker(on),
                Span::from(format!("Q{:<3}", q.n)).fg(ASK),
                if on { who.fg(ACCENT).bold() } else { who },
                Span::from(q.text.clone()),
            ],
            vec![Span::styled(
                format!("to {to}  {:>4}", age(&q.asked_at, now)),
                quiet(),
            )],
            room,
        ));
    }
    if open.is_empty() {
        lines.push(Line::from(Span::styled("  no open questions", quiet())));
    }
    let answered = p.snap().answered.len();
    lines.push(Line::from(vec![
        Span::styled(format!("  {answered} answered  "), quiet()),
        Span::from("⌃a").fg(ACCENT),
        Span::styled(" shows them", quiet()),
    ]));
    lines.push(Line::default());
    if let Some(q) = open.get(p.selected) {
        lines.push(Line::from(Span::styled("─".repeat(room), quiet())));
        lines.extend(look::question(q, now, room));
    }
    (
        lines,
        vec![
            Key("⏎", "send"),
            Key("↑↓", "option"),
            Key("←→", "question"),
            Key("o", "its terminal"),
            Key("⌃a", "answered"),
        ],
    )
}
