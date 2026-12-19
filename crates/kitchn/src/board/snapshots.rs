//! The board's frames over the demo house, kept as text under
//! `tests/snapshots/board/`: every view at two wide sizes, a narrow one and
//! a phone's.
//!
//! A frame that differs from its file fails the test. To write the files
//! again after a deliberate change, run the tests with
//! `KITCHN_UPDATE_SNAPSHOTS=1`, then read each changed frame.

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc;

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::{App, Hit, ItemId, demo, rail};

/// The sizes every screen is drawn at: two wide panes, a narrow one,
/// where the detail moves under the list, and a phone held upright.
const SIZES: [(u16, u16); 4] = [(120, 36), (200, 50), (90, 30), (44, 50)];

/// The screens the snapshot frames show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Screen {
    /// The Tasks list as it opens: needs you and working.
    Active,
    /// Only what needs the owner (`f`).
    NeedsYou,
    /// Every lane, the settled one open (`f f`).
    Everything,
    /// A project with no tasks.
    Empty,
    /// A task opened with Enter.
    Detail,
    Issues,
    Questions,
    Memory,
    Setup,
    /// The board of every project.
    AllProjects,
    /// The confirm box of an answer, over the Tasks list.
    Confirm,
}

impl Screen {
    const EVERY: [Self; 11] = [
        Self::Active,
        Self::NeedsYou,
        Self::Everything,
        Self::Empty,
        Self::Detail,
        Self::Issues,
        Self::Questions,
        Self::Memory,
        Self::Setup,
        Self::AllProjects,
        Self::Confirm,
    ];

    /// Its snapshot's name.
    const fn name(self) -> &'static str {
        match self {
            Self::Active => "tasks",
            Self::NeedsYou => "tasks-needs-you",
            Self::Everything => "tasks-everything",
            Self::Empty => "tasks-empty",
            Self::Detail => "task-detail",
            Self::Issues => "issues",
            Self::Questions => "questions",
            Self::Memory => "memory",
            Self::Setup => "setup",
            Self::AllProjects => "all-projects",
            Self::Confirm => "confirm",
        }
    }
}

/// The task the detail screen opens: a cook in its second fix round.
pub(super) const DETAIL: &str = "acme-i37";

/// Presses `code` on `app`, as the event loop does.
pub(super) fn press(app: &mut App, code: KeyCode) -> super::Step {
    let (refresh, _) = mpsc::channel();
    app.key(KeyEvent::new(code, KeyModifiers::NONE), &refresh)
}

/// The demo board showing `screen`, reached with the keys the owner
/// presses.
pub(super) fn app(house: &Rc<demo::Demo>, screen: Screen) -> App {
    let mut app = App::demo(house, screen == Screen::AllProjects);
    match screen {
        Screen::Active | Screen::AllProjects => {}
        Screen::NeedsYou => {
            press(&mut app, KeyCode::Char('f'));
            app.message.clear();
        }
        Screen::Everything => {
            press(&mut app, KeyCode::Char('f'));
            press(&mut app, KeyCode::Char('f'));
            app.message.clear();
        }
        Screen::Empty => {
            let mut snap = house.snap.clone();
            snap.tasks.clear();
            snap.questions.clear();
            app.take(snap);
        }
        Screen::Detail => {
            app.focus = Some(ItemId::Task(DETAIL.into()));
            app.settle_focus();
            press(&mut app, KeyCode::Enter);
        }
        Screen::Issues => {
            press(&mut app, KeyCode::Tab);
        }
        Screen::Questions => {
            press(&mut app, KeyCode::Tab);
            press(&mut app, KeyCode::Tab);
        }
        Screen::Memory => {
            press(&mut app, KeyCode::BackTab);
            press(&mut app, KeyCode::BackTab);
        }
        Screen::Setup => {
            press(&mut app, KeyCode::BackTab);
        }
        // The list opens on Q3: its second answer, then Enter.
        Screen::Confirm => {
            press(&mut app, KeyCode::Char('2'));
            press(&mut app, KeyCode::Enter);
        }
    }
    app.receive_now();
    app
}

/// `draw` at `width` x `height`, as text: one line per row, trailing
/// blanks cut.
pub(super) fn frame_text(width: u16, height: u16, draw: impl FnOnce(&mut Frame)) -> String {
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height))
        .unwrap_or_else(|e| unreachable!("{e}"));
    term.draw(draw).unwrap_or_else(|e| unreachable!("{e}"));
    let buf = term.backend().buffer();
    let mut text = String::new();
    for y in 0..buf.area.height {
        let line: String = (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect();
        text.push_str(line.trim_end());
        text.push('\n');
    }
    text
}

/// Whether the switch asks to rewrite the snapshots: only `1` does.
fn updating(switch: Option<&str>) -> bool {
    switch == Some("1")
}

#[test]
fn the_board_matches_its_snapshots() {
    crate::util::freeze_clock(Some(demo::NOW_SECS));
    let update = updating(std::env::var("KITCHN_UPDATE_SNAPSHOTS").ok().as_deref());
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/snapshots/board");
    let house = Rc::new(demo::house());
    let mut stale = Vec::new();
    for screen in Screen::EVERY {
        let app = app(&house, screen);
        for (w, h) in SIZES {
            let text = frame_text(w, h, |f| rail::draw(&app, f));
            let path = dir.join(format!("{}-{w}x{h}.txt", screen.name()));
            if update {
                std::fs::create_dir_all(&dir).unwrap_or_else(|e| unreachable!("{e}"));
                std::fs::write(&path, &text).unwrap_or_else(|e| unreachable!("{e}"));
            } else if std::fs::read_to_string(&path).ok().as_deref() != Some(text.as_str()) {
                stale.push(path.display().to_string());
            }
        }
    }
    crate::util::freeze_clock(None);
    assert!(
        stale.is_empty(),
        "frames differ from their snapshots (KITCHN_UPDATE_SNAPSHOTS=1 rewrites them): {stale:#?}"
    );
}

#[test]
fn on_a_phone_the_key_bar_shows_each_entry_whole_once_where_it_is_tapped() {
    crate::util::freeze_clock(Some(demo::NOW_SECS));
    let house = Rc::new(demo::house());
    let (w, h) = (44, 50);
    for screen in Screen::EVERY {
        let app = app(&house, screen);
        let frame: Vec<String> = frame_text(w, h, |f| rail::draw(&app, f))
            .lines()
            .map(str::to_owned)
            .collect();
        let keys = rail::bar_keys(&app, true);
        let rows = crate::board_keys::rows(&keys, usize::from(w) - 1, 3);
        // Every key shows: none is dropped on a phone.
        assert_eq!(
            rows.iter().map(Vec::len).sum::<usize>(),
            keys.len(),
            "{screen:?}: {rows:?}"
        );
        // The bar's rows are the entries joined, nothing drawn over them.
        let want: Vec<String> = rows
            .iter()
            .map(|r| format!(" {}", crate::board_keys::line(r)))
            .collect();
        let got = frame
            .get(frame.len() - want.len()..)
            .map(<[String]>::to_vec);
        assert_eq!(got, Some(want), "{screen:?}: {frame:#?}");
        // Each tap target covers exactly its entry's text.
        let entries: Vec<String> = keys.iter().map(ToString::to_string).collect();
        for (rect, hit) in app.hits.borrow().iter() {
            if let Hit::Key(_) = hit {
                let row = frame.get(usize::from(rect.y)).cloned().unwrap_or_default();
                let text: String = row
                    .chars()
                    .skip(usize::from(rect.x))
                    .take(usize::from(rect.width))
                    .collect();
                assert!(entries.contains(&text), "{screen:?}: tap over {text:?}");
                assert!(rect.right() <= w, "{screen:?}: {rect:?}");
            }
        }
    }
    crate::util::freeze_clock(None);
}

#[test]
fn only_one_rewrites_the_snapshots() {
    assert!(updating(Some("1")));
    assert!(!updating(Some("0")));
    assert!(!updating(Some("")));
    assert!(!updating(Some("yes")));
    assert!(!updating(None));
}
