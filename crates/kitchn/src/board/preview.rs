//! `kitchn board --preview a|b --demo`: the two redesign directions drawn
//! live over the demo house, and `kitchn board --demo` for today's board
//! over the same house. A preview only looks: keys move and switch views,
//! and an action key says what it would do. Nothing is read from kitchn's
//! home, nothing is written, no agent or code host is asked.

use std::time::Duration;

use anyhow::Result;
use ratatui::Frame;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use super::demo::{self, Demo};
use super::look::{self, Key, Lane, Show, place};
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

/// What names an item whatever the list shows: a task by its project and
/// id, a question by its asker and number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ItemId {
    Task { project: String, id: String },
    Question { task: String, n: u32 },
}

impl Item<'_> {
    fn id(&self) -> ItemId {
        match self {
            Self::Task(r) => ItemId::Task {
                project: r.repo.clone(),
                id: r.id.clone(),
            },
            Self::Question(q) => ItemId::Question {
                task: q.task.clone(),
                n: q.n,
            },
        }
    }
}

/// What a preview shows: a screen of the demo house, what is selected, the
/// lanes shown, the last action's message.
pub(super) struct Preview<'a> {
    pub(super) demo: &'a Demo,
    pub(super) screen: Screen,
    pub(super) selected: usize,
    pub(super) show: Show,
    pub(super) message: Option<String>,
    /// Every project's board, not one project's.
    everywhere: bool,
    /// The item [`Screen::Detail`] shows.
    opened: Option<ItemId>,
    /// The Questions section lists the answered questions.
    pub(super) answered: bool,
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
            everywhere: screen == Screen::AllProjects,
            opened: None,
            answered: false,
            empty: Snapshot {
                tasks: Vec::new(),
                questions: Vec::new(),
                owner_questions: 0,
                ..demo.snap.clone()
            },
        };
        if screen == Screen::Detail {
            p.opened = Some(ItemId::Task {
                project: demo::PROJECT.into(),
                id: super::DEMO_DETAIL.into(),
            });
            p.selected = p.position(p.opened.as_ref());
        }
        p
    }

    /// The snapshot shown: every project's on the all-projects board.
    pub(super) fn snap(&self) -> &'a Snapshot {
        if self.everywhere {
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
    pub(super) const fn all_projects(&self) -> bool {
        self.everywhere
    }

    /// The board's project, none on the all-projects board.
    pub(super) fn project(&self) -> Option<&'static str> {
        (!self.everywhere).then_some(demo::PROJECT)
    }

    /// The board's name: the project, or "all projects".
    pub(super) fn title(&self) -> &'static str {
        self.project().unwrap_or(super::ALL_PROJECTS)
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

    /// The sous-chefs' questions to the owner.
    fn owner_questions(&self) -> impl Iterator<Item = &QuestionRow> {
        self.board()
            .questions
            .iter()
            .filter(|q| q.task.ends_with("-sous"))
    }

    /// Whether a question to the owner is about task `r`: the question
    /// stands for the task, so the owner decides once.
    fn asked_about(&self, r: &TaskRow) -> bool {
        self.owner_questions()
            .any(|q| q.about.as_deref() == Some(r.id.as_str()))
    }

    /// The tasks shown in `lane`.
    fn tasks_in(&self, lane: Lane) -> impl Iterator<Item = &TaskRow> {
        self.board()
            .tasks
            .iter()
            .filter(move |r| place(r).lane == lane && !self.asked_about(r))
    }

    /// Each shown lane and its items, needs-you first; owner questions open
    /// the needs-you lane, in place of the tasks they are about.
    pub(super) fn lanes(&self) -> Vec<(Lane, Vec<Item<'_>>)> {
        Lane::ALL
            .into_iter()
            .filter(|l| self.show.keeps(*l))
            .map(|lane| {
                let mut items: Vec<Item> = Vec::new();
                if lane == Lane::NeedsYou {
                    items.extend(self.owner_questions().map(Item::Question));
                }
                items.extend(self.tasks_in(lane).map(Item::Task));
                (lane, items)
            })
            .collect()
    }

    /// How many decisions wait on the owner, whatever is shown: each
    /// question to the owner, and each task needing the owner that no
    /// question stands for.
    pub(super) fn needs_you(&self) -> usize {
        self.owner_questions().count() + self.tasks_in(Lane::NeedsYou).count()
    }

    /// How many tasks sit in `lane`.
    pub(super) fn count(&self, lane: Lane) -> usize {
        self.tasks_in(lane).count()
    }

    /// The shown items in order, for the selection.
    pub(super) fn items(&self) -> Vec<Item<'_>> {
        self.lanes().into_iter().flat_map(|(_, i)| i).collect()
    }

    /// Where item `id` stands in the list, else the top.
    fn position(&self, id: Option<&ItemId>) -> usize {
        self.items()
            .iter()
            .position(|i| Some(&i.id()) == id)
            .unwrap_or(0)
    }

    /// The selected item; on [`Screen::Detail`], the opened one.
    pub(super) fn current(&self) -> Option<Item<'_>> {
        let items = self.items();
        if self.screen == Screen::Detail {
            return items
                .into_iter()
                .find(|i| Some(&i.id()) == self.opened.as_ref());
        }
        items.get(self.selected).copied()
    }

    /// The questions of task `id`, open and answered: its own, and the
    /// owner's about it.
    pub(super) fn questions_of(&self, id: &str) -> Vec<&QuestionRow> {
        let snap = self.snap();
        snap.questions
            .iter()
            .chain(&snap.answered)
            .filter(|q| q.task == id || q.about.as_deref() == Some(id))
            .collect()
    }

    /// The Questions section's list: the open ones, or the answered.
    pub(super) fn question_list(&self) -> &[QuestionRow] {
        let snap = self.snap();
        if self.answered {
            &snap.answered
        } else {
            &snap.questions
        }
    }

    /// The Issues section's rows and errors: one project's only.
    pub(super) fn issues(&self) -> (Vec<crate::board_issues::IssueRow>, Vec<String>) {
        if self.everywhere {
            return (
                Vec::new(),
                vec!["Issues belong to one project: A goes back to acme.".into()],
            );
        }
        crate::board_issues::rows(self.demo.issues.clone())
    }

    /// The Memory section's rows: one project's only.
    pub(super) fn memory(&self) -> Vec<crate::board_memory::Row> {
        if self.everywhere {
            return Vec::new();
        }
        crate::board_memory::rows(&self.demo.memory, &self.demo.proposals, demo::CAP)
    }

    /// The facts kept and the proposals waiting, for the counts.
    pub(super) fn memory_counts(&self) -> (usize, usize) {
        if self.everywhere {
            (0, 0)
        } else {
            (self.demo.facts(), self.demo.proposals.len())
        }
    }

    /// How many rows a list section holds, for moving the selection: what
    /// its list shows and can select.
    fn len(&self) -> usize {
        match self.screen {
            Screen::Issues => self.issues().0.len(),
            Screen::Questions => self.question_list().len(),
            Screen::Memory => look::memory_picks(&self.memory()).len(),
            Screen::Setup | Screen::Detail => 0,
            Screen::Cooking
            | Screen::NeedsYou
            | Screen::All
            | Screen::Empty
            | Screen::AllProjects => self.items().len(),
        }
    }

    /// The tasks screen to come back to.
    const fn home(&self) -> Screen {
        if self.everywhere {
            Screen::AllProjects
        } else {
            Screen::Cooking
        }
    }

    /// The keys that act on what is focused, in the order the key bar
    /// shows them: the one table the bar and the handler both read.
    pub(super) fn binds(&self) -> Vec<Bind> {
        let mut binds = match self.screen {
            Screen::Detail => match self.current() {
                Some(Item::Task(r)) => task_binds(r),
                Some(Item::Question(_)) => {
                    vec![Bind::new(
                        Press::Enter,
                        "send",
                        Does::Say("would send the recommended answer"),
                    )]
                }
                None => Vec::new(),
            },
            Screen::Issues => self.issue_binds(),
            Screen::Questions => self.question_binds(),
            Screen::Memory => self.memory_binds(),
            Screen::Setup => vec![
                Bind::new(
                    Press::Enter,
                    "edit",
                    Does::Say("would edit the selected setting"),
                ),
                Bind::new(
                    Press::LeftRight,
                    "agent",
                    Does::Say("would switch the station's agent"),
                ),
                Bind::new(
                    Press::Ctrl('s'),
                    "save",
                    Does::Say("would save the settings"),
                ),
                Bind::new(
                    Press::Esc,
                    "discard",
                    Does::Say("would discard the changes"),
                ),
            ],
            Screen::Cooking
            | Screen::NeedsYou
            | Screen::All
            | Screen::Empty
            | Screen::AllProjects => self.task_list_binds(),
        };
        if self.screen == Screen::Detail {
            binds.push(Bind::new(Press::Esc, "back", Does::Back));
        } else if self.len() > 1 {
            binds.insert(
                binds.iter().take_while(|b| b.press == Press::Enter).count(),
                Bind::new(Press::UpDown, "move", Does::Move),
            );
        }
        binds.extend([
            Bind::new(Press::Digits, "sections", Does::Section),
            Bind::new(Press::Char('q'), "quit", Does::Quit),
        ]);
        binds
    }

    fn task_list_binds(&self) -> Vec<Bind> {
        let mut binds = match self.current() {
            Some(Item::Task(r)) => {
                let mut b = vec![Bind::new(Press::Enter, "open", Does::Open)];
                b.extend(task_binds(r));
                b
            }
            Some(Item::Question(_)) => vec![Bind::new(Press::Enter, "answer", Does::Open)],
            None => Vec::new(),
        };
        binds.push(Bind::new(
            Press::Char('n'),
            "new cook",
            Does::Say("would open the new-cook line"),
        ));
        if self.screen == Screen::Empty {
            binds.push(Bind::new(
                Press::Char('2'),
                "issues",
                Does::Go(Screen::Issues),
            ));
        } else {
            binds.push(Bind::new(Press::Char('f'), "filter", Does::Filter));
        }
        binds.push(Bind::new(
            Press::Char('A'),
            if self.everywhere {
                "acme"
            } else {
                "all projects"
            },
            Does::Everywhere,
        ));
        binds
    }

    fn issue_binds(&self) -> Vec<Bind> {
        let (rows, _) = self.issues();
        let mut binds = Vec::new();
        if rows.get(self.selected).is_some_and(|r| r.ready) {
            binds.push(Bind::new(
                Press::Enter,
                "cook it",
                Does::Say("would start a cook on it"),
            ));
        }
        if self.everywhere {
            binds.push(Bind::new(Press::Char('A'), "acme", Does::Everywhere));
        } else {
            binds.push(Bind::new(
                Press::Char('r'),
                "refresh",
                Does::Say("would read the issues again"),
            ));
        }
        binds
    }

    fn question_binds(&self) -> Vec<Bind> {
        let mut binds = Vec::new();
        if !self.answered && !self.question_list().is_empty() {
            binds.extend([
                Bind::new(
                    Press::Enter,
                    "send",
                    Does::Say("would send the recommended answer"),
                ),
                Bind::new(
                    Press::Char('o'),
                    "its terminal",
                    Does::Say("would bring up the asker's terminal in Rex"),
                ),
            ]);
        }
        binds.push(Bind::new(
            Press::Ctrl('a'),
            if self.answered { "open" } else { "answered" },
            Does::Answered,
        ));
        binds
    }

    fn memory_binds(&self) -> Vec<Bind> {
        let rows = self.memory();
        match look::memory_picks(&rows).get(self.selected) {
            Some(crate::board_memory::Row::Proposal(_)) => vec![
                Bind::new(Press::Enter, "accept", Does::Say("would keep the fact")),
                Bind::new(
                    Press::Char('d'),
                    "reject",
                    Does::Say("would ask before rejecting the proposal"),
                ),
                Bind::new(
                    Press::Char('e'),
                    "edit file",
                    Does::Say("would open the file in $EDITOR"),
                ),
            ],
            Some(_) => vec![Bind::new(
                Press::Char('e'),
                "edit file",
                Does::Say("would open the file in $EDITOR"),
            )],
            None if self.everywhere => vec![Bind::new(Press::Char('A'), "acme", Does::Everywhere)],
            None => Vec::new(),
        }
    }

    /// The key bar's keys.
    pub(super) fn keys(&self) -> Vec<Key> {
        self.binds()
            .iter()
            .map(|b| Key(b.press.label(), b.what))
            .collect()
    }
}

/// A task's own action keys.
fn task_binds(r: &TaskRow) -> Vec<Bind> {
    let p = place(r);
    let mut binds = Vec::new();
    match (p.lane, r.step) {
        (Lane::NeedsYou, Some(crate::board_detail::Stage::Ready)) => binds.push(Bind::new(
            Press::Char('p'),
            "push + PR",
            Does::Say("would ask to push and open its pull request"),
        )),
        (Lane::NeedsYou, Some(crate::board_detail::Stage::Failed)) => binds.push(Bind::new(
            Press::Char('c'),
            "cook again",
            Does::Say("would start the cook again"),
        )),
        _ => {}
    }
    if r.state.is_live() || matches!(r.state, kitchn_core::TaskState::Blocked(_)) {
        binds.push(Bind::new(
            Press::Char('o'),
            "its terminal",
            Does::Say("would bring up its terminal in Rex"),
        ));
    }
    if matches!(r.step, Some(crate::board_detail::Stage::InReview)) {
        binds.push(Bind::new(
            Press::Char('g'),
            "refresh PR",
            Does::Say("would ask the code host about its pull request"),
        ));
    }
    binds
}

/// A key or a pair of keys, as the bar shows it and as it is pressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Press {
    Char(char),
    Ctrl(char),
    Enter,
    Esc,
    /// ↑↓, or j and k.
    UpDown,
    LeftRight,
    /// 1 to 5.
    Digits,
}

impl Press {
    /// Whether `k` is this press.
    fn hit(self, k: &KeyEvent) -> bool {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        match self {
            Self::Char(c) => !ctrl && k.code == KeyCode::Char(c),
            Self::Ctrl(c) => ctrl && k.code == KeyCode::Char(c),
            Self::Enter => k.code == KeyCode::Enter,
            Self::Esc => k.code == KeyCode::Esc,
            Self::UpDown => {
                !ctrl
                    && matches!(
                        k.code,
                        KeyCode::Up | KeyCode::Down | KeyCode::Char('j' | 'k')
                    )
            }
            Self::LeftRight => matches!(k.code, KeyCode::Left | KeyCode::Right),
            Self::Digits => !ctrl && matches!(k.code, KeyCode::Char('1'..='5')),
        }
    }

    /// How the key bar names it.
    const fn label(self) -> &'static str {
        match self {
            Self::Char('n') => "n",
            Self::Char('f') => "f",
            Self::Char('A') => "A",
            Self::Char('2') => "2",
            Self::Char('r') => "r",
            Self::Char('o') => "o",
            Self::Char('d') => "d",
            Self::Char('e') => "e",
            Self::Char('p') => "p",
            Self::Char('c') => "c",
            Self::Char('g') => "g",
            Self::Char('q') => "q",
            Self::Char(_) => "?",
            Self::Ctrl('a') => "⌃a",
            Self::Ctrl('s') => "⌃s",
            Self::Ctrl(_) => "⌃?",
            Self::Enter => "⏎",
            Self::Esc => "esc",
            Self::UpDown => "↑↓",
            Self::LeftRight => "←→",
            Self::Digits => "1-5",
        }
    }

    /// Key events that are this press, for tests.
    #[cfg(test)]
    fn events(self) -> Vec<KeyEvent> {
        let plain = |c| KeyEvent::new(c, KeyModifiers::NONE);
        match self {
            Self::Char(c) => vec![plain(KeyCode::Char(c))],
            Self::Ctrl(c) => vec![KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)],
            Self::Enter => vec![plain(KeyCode::Enter)],
            Self::Esc => vec![plain(KeyCode::Esc)],
            Self::UpDown => vec![plain(KeyCode::Down), plain(KeyCode::Up)],
            Self::LeftRight => vec![plain(KeyCode::Left), plain(KeyCode::Right)],
            Self::Digits => vec![plain(KeyCode::Char('3')), plain(KeyCode::Char('1'))],
        }
    }
}

/// What a key does in a preview.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Does {
    /// An action: the status line says what it would do.
    Say(&'static str),
    Move,
    Open,
    Back,
    Filter,
    Answered,
    Section,
    Go(Screen),
    Everywhere,
    Quit,
}

/// A key the focused item answers to.
#[derive(Debug, Clone, Copy)]
pub(super) struct Bind {
    press: Press,
    what: &'static str,
    does: Does,
}

impl Bind {
    const fn new(press: Press, what: &'static str, does: Does) -> Self {
        Self { press, what, does }
    }
}

/// Draws `p` in `direction`.
pub(super) fn draw(direction: Direction, p: &Preview, frame: &mut Frame) {
    match direction {
        Direction::A => super::pass::draw(p, frame),
        Direction::B => super::rail::draw(p, frame),
    }
}

/// A key in a direction's preview; false to leave. Only the keys the
/// focused item lists act, and Tab, which steps through the sections.
fn key(p: &mut Preview, k: &KeyEvent) -> bool {
    p.message = None;
    let Some(bind) = p.binds().into_iter().find(|b| b.press.hit(k)) else {
        match k.code {
            KeyCode::Tab => go(p, (p.section() + 1) % SECTIONS.len()),
            KeyCode::BackTab => go(p, (p.section() + SECTIONS.len() - 1) % SECTIONS.len()),
            _ => {}
        }
        return true;
    };
    match bind.does {
        Does::Quit => return false,
        Does::Say(what) => p.message = Some(what.to_owned()),
        Does::Move => {
            if matches!(k.code, KeyCode::Up | KeyCode::Char('k')) {
                p.selected = p.selected.saturating_sub(1);
            } else {
                p.selected = (p.selected + 1).min(p.len().saturating_sub(1));
            }
        }
        Does::Open => {
            p.opened = p.current().map(|i| i.id());
            p.screen = Screen::Detail;
        }
        Does::Back => {
            p.screen = p.home();
            let opened = p.opened.take();
            p.selected = p.position(opened.as_ref());
        }
        Does::Filter => {
            p.show = p.show.next();
            p.selected = 0;
        }
        Does::Answered => {
            p.answered = !p.answered;
            p.selected = 0;
        }
        Does::Section => {
            if let KeyCode::Char(c) = k.code {
                let at = c
                    .to_digit(10)
                    .and_then(|d| usize::try_from(d).ok())
                    .unwrap_or(1);
                go(p, at.saturating_sub(1));
            }
        }
        Does::Go(screen) => {
            p.screen = screen;
            p.selected = 0;
        }
        Does::Everywhere => {
            p.everywhere = !p.everywhere;
            if p.section() == 0 {
                p.screen = p.home();
            }
            p.selected = 0;
        }
    }
    true
}

/// Moves to section `at`, from 0.
fn go(p: &mut Preview, at: usize) {
    p.screen = match SECTIONS.get(at).map(|(s, _)| *s) {
        Some(Screen::Cooking) | None => p.home(),
        Some(s) => s,
    };
    p.selected = 0;
    p.answered = false;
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
            && !key(&mut p, &k)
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
    let demo = Demo::new()?;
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

    fn press(p: &mut Preview, code: KeyCode) -> bool {
        key(p, &KeyEvent::new(code, KeyModifiers::NONE))
    }

    /// What a key can change, to tell whether it did anything.
    fn seen(p: &Preview) -> String {
        format!(
            "{:?} {} {:?} {:?} {} {} {:?}",
            p.screen, p.selected, p.show, p.message, p.everywhere, p.answered, p.opened
        )
    }

    #[test]
    fn needs_you_counts_each_owner_decision_once() {
        let demo = demo::house();
        let p = Preview::new(&demo, Screen::Cooking);
        // The sous-chef's question about pushing #35 stands for #35; the
        // failed cook #39. Not cook #44's question to its sous-chef, not
        // the written task waiting for its inspection.
        assert_eq!(p.needs_you(), 2);
        let first = p.lanes();
        assert_eq!(
            first.first().map(|(l, i)| (*l, i.len())),
            Some((Lane::NeedsYou, 2))
        );
        assert!(
            !p.items()
                .iter()
                .any(|i| matches!(i, Item::Task(r) if r.id == "acme-i35"))
        );
        // Every project: the demo sous-chef's question too.
        assert_eq!(Preview::new(&demo, Screen::AllProjects).needs_you(), 3);
    }

    #[test]
    fn two_questions_about_one_task_are_two_decisions() {
        let mut demo = demo::house();
        let mut again = demo
            .snap
            .questions
            .iter()
            .find(|q| q.about.is_some())
            .cloned()
            .unwrap_or_else(|| unreachable!("the demo asks about #35"));
        again.n += 10;
        demo.snap.questions.push(again);
        let p = Preview::new(&demo, Screen::Cooking);
        assert_eq!(p.needs_you(), 3);
        assert_eq!(p.count(Lane::NeedsYou), 1);
    }

    #[test]
    fn filters_hide_lanes_and_the_empty_board_has_none() {
        let demo = demo::house();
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
        let demo = demo::house();
        let mut p = Preview::new(&demo, Screen::Cooking);
        assert!(press(&mut p, KeyCode::Char('3')));
        assert_eq!(p.screen, Screen::Questions);
        assert!(press(&mut p, KeyCode::Tab));
        assert_eq!(p.screen, Screen::Memory);
        assert!(press(&mut p, KeyCode::Char('1')));
        assert!(press(&mut p, KeyCode::Char('j')));
        assert_eq!(p.selected, 1);
        assert!(press(&mut p, KeyCode::Enter));
        assert_eq!(p.screen, Screen::Detail);
        assert!(press(&mut p, KeyCode::Char('c')));
        assert!(p.message.as_deref().is_some_and(|m| m.starts_with("would")));
        assert!(press(&mut p, KeyCode::Esc));
        assert_eq!((p.screen, p.selected), (Screen::Cooking, 1));
        assert!(!press(&mut p, KeyCode::Char('q')));
    }

    #[test]
    fn an_unlisted_key_does_nothing() {
        let demo = demo::house();
        let mut p = Preview::new(&demo, Screen::Questions);
        p.message = None;
        let before = seen(&p);
        // Questions list no p: pushing is the task's key, not the list's.
        assert!(press(&mut p, KeyCode::Char('p')));
        assert_eq!(seen(&p), before);
    }

    #[test]
    fn every_listed_key_does_something_on_every_screen() {
        let demo = demo::house();
        for screen in Screen::EVERY {
            for everywhere in [false, true] {
                for at in 0..12 {
                    let fresh = || {
                        let mut p = Preview::new(&demo, screen);
                        if everywhere != p.everywhere {
                            p.everywhere = everywhere;
                        }
                        p.selected = at;
                        p.message = None;
                        p
                    };
                    let p = fresh();
                    if at > 0 && at >= p.len() {
                        continue;
                    }
                    for bind in p.binds() {
                        let acted = bind.press.events().iter().any(|k| {
                            let mut p = fresh();
                            let before = seen(&p);
                            !key(&mut p, k) || seen(&p) != before
                        });
                        assert!(
                            acted,
                            "{} on {screen:?} (everywhere {everywhere}, row {at}) does nothing",
                            bind.press.label()
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn ctrl_a_shows_the_answered_questions() {
        let demo = demo::house();
        let mut p = Preview::new(&demo, Screen::Questions);
        assert!(key(
            &mut p,
            &KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL)
        ));
        assert!(p.answered);
        assert_eq!(p.question_list().len(), demo.snap.answered.len());
        // A plain a is not ⌃a.
        assert!(press(&mut p, KeyCode::Char('a')));
        assert!(p.answered);
    }

    #[test]
    fn the_selection_stays_in_range() {
        let demo = demo::house();
        let mut p = Preview::new(&demo, Screen::NeedsYou);
        for _ in 0..20 {
            press(&mut p, KeyCode::Down);
        }
        assert_eq!(p.selected, 1);
        press(&mut p, KeyCode::Up);
        assert_eq!(p.selected, 0);
    }

    #[test]
    fn memory_moves_over_its_listed_proposals_and_files_only() {
        let demo = demo::house();
        let mut p = Preview::new(&demo, Screen::Memory);
        // Two proposals, then all.md and cook.md: the files with facts.
        for _ in 0..9 {
            press(&mut p, KeyCode::Char('j'));
        }
        assert_eq!(p.selected, 3);
        press(&mut p, KeyCode::Char('j'));
        assert_eq!(p.selected, 3);
        assert!(!p.binds().is_empty());
        assert!(p.keys().iter().any(|k| k.1 == "edit file"));
    }

    #[test]
    fn the_detail_screen_opens_on_the_demos_detail_task() {
        let demo = demo::house();
        let p = Preview::new(&demo, Screen::Detail);
        assert!(matches!(p.current(), Some(Item::Task(r)) if r.id == super::super::DEMO_DETAIL));
    }

    #[test]
    fn enter_on_all_projects_opens_that_rows_own_item() {
        let demo = demo::house();
        let mut p = Preview::new(&demo, Screen::AllProjects);
        let first = p.items().first().map(Item::id);
        assert!(
            matches!(&first, Some(ItemId::Question { task, .. }) if task == "demo-sous"),
            "{first:?}"
        );
        assert!(press(&mut p, KeyCode::Enter));
        assert_eq!(p.screen, Screen::Detail);
        assert_eq!(p.current().map(|i| i.id()), first);
        assert!(press(&mut p, KeyCode::Esc));
        assert_eq!((p.screen, p.selected), (Screen::AllProjects, 0));
    }

    #[test]
    fn all_projects_shows_no_one_projects_issues_or_memory() {
        let demo = demo::house();
        let p = Preview::new(&demo, Screen::AllProjects);
        assert!(p.issues().0.is_empty());
        assert!(p.memory().is_empty());
        assert_eq!(p.memory_counts(), (0, 0));
        let one = Preview::new(&demo, Screen::Cooking);
        assert_eq!(one.memory_counts(), (12, 2));
    }
}
