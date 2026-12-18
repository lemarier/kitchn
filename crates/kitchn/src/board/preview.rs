//! `kitchn board --preview a|b --demo`: the two redesign directions drawn
//! live over the demo house, and `kitchn board --demo` for today's board
//! over the same house. A preview only looks: keys move and switch views,
//! and an action key says what it would do. Nothing is read from kitchn's
//! home, nothing is written, no agent or code host is asked.

use std::time::Duration;

use anyhow::Result;
use ratatui::Frame;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind};

use super::demo::{self, Demo};
use super::look::{Lane, Show, place};
use super::{App, Screen, Snapshot, TaskRow};
use crate::board_questions::QuestionRow;

/// A redesign direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum Direction {
    /// "The pass": one screen ordered by what needs the owner.
    A,
    /// "The ticket rail": a grouped list beside a rich detail.
    B,
}

/// One thing on the pass or the rail: a task, or a sous-chef's question to
/// the owner.
#[derive(Clone, Copy)]
pub(super) enum Item<'a> {
    Task(&'a TaskRow),
    Question(&'a QuestionRow),
}

/// What a preview shows: a screen of the demo house, what is selected, the
/// lanes shown, the last action's message.
pub(super) struct Preview<'a> {
    pub(super) demo: &'a Demo,
    pub(super) screen: Screen,
    pub(super) selected: usize,
    pub(super) show: Show,
    pub(super) message: Option<String>,
    /// The empty project's snapshot, for [`Screen::Empty`].
    empty: Snapshot,
}

/// The sections, numbered as their keys.
pub(super) const SECTIONS: [(Screen, &str); 5] = [
    (Screen::Cooking, "Pass"),
    (Screen::Issues, "Issues"),
    (Screen::Questions, "Questions"),
    (Screen::Memory, "Memory"),
    (Screen::Setup, "Setup"),
];

impl<'a> Preview<'a> {
    /// `screen` of the demo, as its snapshot shows it.
    pub(super) fn new(demo: &'a Demo, screen: Screen) -> Self {
        let mut p = Self {
            demo,
            screen,
            selected: 0,
            show: match screen {
                Screen::NeedsYou => Show::NeedsYou,
                Screen::All | Screen::AllProjects => Show::Everything,
                Screen::Cooking
                | Screen::Empty
                | Screen::Detail
                | Screen::Issues
                | Screen::Questions
                | Screen::Memory
                | Screen::Setup => Show::Active,
            },
            message: (screen == Screen::Questions).then(|| "answered the sous-chef".into()),
            empty: Snapshot {
                tasks: Vec::new(),
                questions: Vec::new(),
                owner_questions: 0,
                ..demo.snap.clone()
            },
        };
        if screen == Screen::Detail {
            p.selected = p
                .items()
                .iter()
                .position(|i| matches!(i, Item::Task(r) if r.id == super::DEMO_DETAIL))
                .unwrap_or(0);
        }
        p
    }

    /// The snapshot shown: every project's on the all-projects board.
    pub(super) fn snap(&self) -> &'a Snapshot {
        if self.screen == Screen::AllProjects {
            &self.demo.all
        } else {
            &self.demo.snap
        }
    }

    /// The board's snapshot: the empty one on [`Screen::Empty`].
    pub(super) fn board(&self) -> &Snapshot {
        if self.screen == Screen::Empty {
            &self.empty
        } else {
            self.snap()
        }
    }

    /// Whether every project shows.
    pub(super) fn all_projects(&self) -> bool {
        self.screen == Screen::AllProjects
    }

    /// The board's name: the project, or "all projects".
    pub(super) fn title(&self) -> &'static str {
        if self.all_projects() {
            super::ALL_PROJECTS
        } else {
            demo::PROJECT
        }
    }

    /// The section a screen belongs to, from 0.
    pub(super) fn section(&self) -> usize {
        match self.screen {
            Screen::Issues => 1,
            Screen::Questions => 2,
            Screen::Memory => 3,
            Screen::Setup => 4,
            Screen::Cooking
            | Screen::NeedsYou
            | Screen::All
            | Screen::Empty
            | Screen::Detail
            | Screen::AllProjects => 0,
        }
    }

    /// Each shown lane and its items, needs-you first; owner questions open
    /// the needs-you lane.
    pub(super) fn lanes(&self) -> Vec<(Lane, Vec<Item<'_>>)> {
        let snap = self.board();
        Lane::ALL
            .into_iter()
            .filter(|l| self.show.keeps(*l))
            .map(|lane| {
                let mut items: Vec<Item> = Vec::new();
                if lane == Lane::NeedsYou {
                    items.extend(
                        snap.questions
                            .iter()
                            .filter(|q| q.task.ends_with("-sous"))
                            .map(Item::Question),
                    );
                }
                items.extend(
                    snap.tasks
                        .iter()
                        .filter(|r| place(r).lane == lane)
                        .map(Item::Task),
                );
                (lane, items)
            })
            .collect()
    }

    /// How many things need the owner, whatever is shown.
    pub(super) fn needs_you(&self) -> usize {
        let snap = self.board();
        snap.questions
            .iter()
            .filter(|q| q.task.ends_with("-sous"))
            .count()
            + snap
                .tasks
                .iter()
                .filter(|r| place(r).lane == Lane::NeedsYou)
                .count()
    }

    /// How many tasks sit in `lane`.
    pub(super) fn count(&self, lane: Lane) -> usize {
        self.board()
            .tasks
            .iter()
            .filter(|r| place(r).lane == lane)
            .count()
    }

    /// The shown items in order, for the selection.
    pub(super) fn items(&self) -> Vec<Item<'_>> {
        self.lanes().into_iter().flat_map(|(_, i)| i).collect()
    }

    /// The selected item.
    pub(super) fn current(&self) -> Option<Item<'_>> {
        self.items().get(self.selected).copied()
    }

    /// The questions of task `id`, open and answered.
    pub(super) fn questions_of(&self, id: &str) -> Vec<&QuestionRow> {
        let snap = self.snap();
        snap.questions
            .iter()
            .chain(&snap.answered)
            .filter(|q| q.task == id)
            .collect()
    }

    /// The Issues section's rows and errors.
    pub(super) fn issues(&self) -> (Vec<crate::board_issues::IssueRow>, Vec<String>) {
        crate::board_issues::rows(self.demo.issues.clone())
    }

    /// The Memory section's rows.
    pub(super) fn memory(&self) -> Vec<crate::board_memory::Row> {
        crate::board_memory::rows(&self.demo.memory, &self.demo.proposals, demo::CAP)
    }

    /// How many rows a list section holds, for moving the selection.
    fn len(&self) -> usize {
        match self.screen {
            Screen::Issues => self.issues().0.len(),
            Screen::Questions => self.snap().questions.len(),
            Screen::Memory => self.memory().len(),
            Screen::Setup => 0,
            Screen::Cooking
            | Screen::NeedsYou
            | Screen::All
            | Screen::Empty
            | Screen::Detail
            | Screen::AllProjects => self.items().len(),
        }
    }
}

/// Draws `p` in `direction`.
pub(super) fn draw(direction: Direction, p: &Preview, frame: &mut Frame) {
    match direction {
        Direction::A => super::pass::draw(p, frame),
        Direction::B => super::rail::draw(p, frame),
    }
}

/// What an action key would do, said in the status line.
fn would(key: char) -> Option<&'static str> {
    Some(match key {
        'n' => "would open the new-cook line",
        'p' => "would ask to push and open its pull request",
        'c' => "would start the cook again",
        'o' => "would bring up its terminal in Rex",
        'g' => "would ask the code host about its pull request",
        'r' => "would read the house again",
        'a' => "would open its question",
        'd' => "would ask before rejecting the proposal",
        'e' => "would open the file in $EDITOR",
        _ => return None,
    })
}

/// A key in a direction's preview; false to leave.
fn key(p: &mut Preview, code: KeyCode) -> bool {
    p.message = None;
    let section = |i: usize| SECTIONS.get(i).map_or(Screen::Cooking, |(s, _)| *s);
    match code {
        KeyCode::Esc if p.screen == Screen::Detail => p.screen = Screen::Cooking,
        KeyCode::Char('q') | KeyCode::Esc => return false,
        KeyCode::Tab => {
            p.screen = section((p.section() + 1) % SECTIONS.len());
            p.selected = 0;
        }
        KeyCode::BackTab => {
            p.screen = section((p.section() + SECTIONS.len() - 1) % SECTIONS.len());
            p.selected = 0;
        }
        KeyCode::Char(c @ '1'..='5') => {
            p.screen = section(
                c.to_digit(10)
                    .and_then(|d| usize::try_from(d).ok())
                    .unwrap_or(1)
                    .saturating_sub(1),
            );
            p.selected = 0;
        }
        KeyCode::Char('A') => {
            p.screen = if p.all_projects() {
                Screen::Cooking
            } else {
                Screen::AllProjects
            };
            p.selected = 0;
        }
        KeyCode::Char('f') if p.section() == 0 => {
            p.show = p.show.next();
            p.selected = 0;
        }
        KeyCode::Down | KeyCode::Char('j') => {
            p.selected = (p.selected + 1).min(p.len().saturating_sub(1));
        }
        KeyCode::Up | KeyCode::Char('k') => p.selected = p.selected.saturating_sub(1),
        KeyCode::Enter if p.section() == 0 => p.screen = Screen::Detail,
        KeyCode::Char(c) => p.message = would(c).map(str::to_owned),
        _ => {}
    }
    true
}

/// Today's board over the demo: Tab cycles its screens, q quits.
fn run_current(terminal: &mut ratatui::DefaultTerminal, demo: &Demo) -> Result<()> {
    // One board per screen, made once: each reads the demo's memory
    // through a temporary folder.
    let mut apps: Vec<App> = Screen::EVERY.iter().map(|s| App::demo(demo, *s)).collect();
    let mut at = 0;
    loop {
        if let Some(app) = apps.get_mut(at) {
            terminal.draw(|f| app.draw(f))?;
        }
        if !event::poll(Duration::from_millis(250))? {
            continue;
        }
        if let Event::Key(k) = event::read()?
            && k.kind == KeyEventKind::Press
        {
            match k.code {
                KeyCode::Char('q') | KeyCode::Esc => return Ok(()),
                KeyCode::Tab => at = (at + 1) % Screen::EVERY.len(),
                KeyCode::BackTab => at = (at + Screen::EVERY.len() - 1) % Screen::EVERY.len(),
                _ => {}
            }
        }
    }
}

fn run_direction(
    terminal: &mut ratatui::DefaultTerminal,
    demo: &Demo,
    direction: Direction,
) -> Result<()> {
    let mut p = Preview::new(demo, Screen::Cooking);
    loop {
        terminal.draw(|f| draw(direction, &p, f))?;
        if !event::poll(Duration::from_millis(250))? {
            continue;
        }
        if let Event::Key(k) = event::read()?
            && k.kind == KeyEventKind::Press
            && !key(&mut p, k.code)
        {
            return Ok(());
        }
    }
}

/// `kitchn board --demo [--preview a|b]`.
///
/// # Errors
/// When the terminal cannot be drawn on.
pub(crate) fn run(direction: Option<Direction>) -> Result<()> {
    crate::util::freeze_clock(Some(demo::NOW_SECS));
    let demo = Demo::new();
    let mut terminal = ratatui::init();
    let result = match direction {
        Some(d) => run_direction(&mut terminal, &demo, d),
        None => run_current(&mut terminal, &demo),
    };
    ratatui::restore();
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn needs_you_counts_owner_questions_and_owner_actions_only() {
        let demo = Demo::new();
        let p = Preview::new(&demo, Screen::Cooking);
        // The sous-chef's push question, the failed cook #39 and the sound
        // cook #35; not cook #44's question to its sous-chef, not the
        // written task waiting for its inspection.
        assert_eq!(p.needs_you(), 3);
        let first = p.lanes();
        assert_eq!(
            first.first().map(|(l, i)| (*l, i.len())),
            Some((Lane::NeedsYou, 3))
        );
    }

    #[test]
    fn filters_hide_lanes_and_the_empty_board_has_none() {
        let demo = Demo::new();
        let lanes = |s| {
            Preview::new(&demo, s)
                .lanes()
                .iter()
                .map(|(l, _)| *l)
                .collect::<Vec<_>>()
        };
        assert_eq!(lanes(Screen::NeedsYou), [Lane::NeedsYou]);
        assert_eq!(lanes(Screen::Cooking), [Lane::NeedsYou, Lane::Working]);
        assert_eq!(lanes(Screen::All).len(), 3);
        assert!(Preview::new(&demo, Screen::Empty).items().is_empty());
    }

    #[test]
    fn keys_move_switch_and_only_say_what_actions_would_do() {
        let demo = Demo::new();
        let mut p = Preview::new(&demo, Screen::Cooking);
        assert!(key(&mut p, KeyCode::Char('3')));
        assert_eq!(p.screen, Screen::Questions);
        assert!(key(&mut p, KeyCode::Tab));
        assert_eq!(p.screen, Screen::Memory);
        assert!(key(&mut p, KeyCode::Char('1')));
        assert!(key(&mut p, KeyCode::Char('j')));
        assert_eq!(p.selected, 1);
        assert!(key(&mut p, KeyCode::Enter));
        assert_eq!(p.screen, Screen::Detail);
        assert!(key(&mut p, KeyCode::Char('p')));
        assert!(p.message.as_deref().is_some_and(|m| m.starts_with("would")));
        assert!(key(&mut p, KeyCode::Esc));
        assert_eq!(p.screen, Screen::Cooking);
        assert!(!key(&mut p, KeyCode::Char('q')));
    }

    #[test]
    fn the_selection_stays_in_range() {
        let demo = Demo::new();
        let mut p = Preview::new(&demo, Screen::NeedsYou);
        for _ in 0..20 {
            key(&mut p, KeyCode::Down);
        }
        assert_eq!(p.selected, 2);
        key(&mut p, KeyCode::Up);
        assert_eq!(p.selected, 1);
    }

    #[test]
    fn the_detail_screen_opens_on_the_demos_detail_task() {
        let demo = Demo::new();
        let p = Preview::new(&demo, Screen::Detail);
        assert!(matches!(p.current(), Some(Item::Task(r)) if r.id == super::super::DEMO_DETAIL));
    }
}
