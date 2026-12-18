//! The board's frames over the demo house, kept as text under
//! `tests/snapshots/board/`: today's board (`current/`) and the two
//! redesign directions (`direction-a/`, `direction-b/`).
//!
//! A frame that differs from its file fails the test. To write the files
//! again after a deliberate change, run the tests with
//! `KITCHN_UPDATE_SNAPSHOTS=1`.

use std::path::PathBuf;

use ratatui::Frame;

use super::{App, Screen, demo};

/// The sizes every screen is drawn at.
const SIZES: [(u16, u16); 2] = [(120, 36), (200, 50)];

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

fn dir(set: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/snapshots/board")
        .join(set)
}

/// Checks (or, with `KITCHN_UPDATE_SNAPSHOTS=1`, writes) every screen of
/// `set` drawn by `draw`.
pub(super) fn check(set: &str, draw: impl Fn(Screen, &mut Frame)) {
    let update = updating(std::env::var("KITCHN_UPDATE_SNAPSHOTS").ok().as_deref());
    let dir = dir(set);
    let mut stale = Vec::new();
    for screen in Screen::EVERY {
        for (w, h) in SIZES {
            let text = frame_text(w, h, |f| draw(screen, f));
            let path = dir.join(format!("{}-{w}x{h}.txt", screen.name()));
            if update {
                std::fs::create_dir_all(&dir).unwrap_or_else(|e| unreachable!("{e}"));
                std::fs::write(&path, &text).unwrap_or_else(|e| unreachable!("{e}"));
            } else if std::fs::read_to_string(&path).ok().as_deref() != Some(text.as_str()) {
                stale.push(path.display().to_string());
            }
        }
    }
    assert!(
        stale.is_empty(),
        "frames differ from their snapshots (KITCHN_UPDATE_SNAPSHOTS=1 rewrites them): {stale:#?}"
    );
}

#[test]
fn todays_board_matches_its_snapshots() {
    crate::util::freeze_clock(Some(demo::NOW_SECS));
    let house = demo::house();
    check("current", |screen, f| App::demo(&house, screen).draw(f));
    crate::util::freeze_clock(None);
}

#[test]
fn direction_a_matches_its_snapshots() {
    use super::preview::{Direction, Preview, draw};
    crate::util::freeze_clock(Some(demo::NOW_SECS));
    let house = demo::house();
    check("direction-a", |screen, f| {
        draw(Direction::A, &Preview::new(&house, screen), f);
    });
    crate::util::freeze_clock(None);
}

#[test]
fn direction_b_matches_its_snapshots() {
    use super::preview::{Direction, Preview, draw};
    crate::util::freeze_clock(Some(demo::NOW_SECS));
    let house = demo::house();
    check("direction-b", |screen, f| {
        draw(Direction::B, &Preview::new(&house, screen), f);
    });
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
