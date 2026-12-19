//! The board's Issues view: what `kitchn next` lists for the project, ready
//! issues first, beside the selected one. Enter on a ready one cooks it; on
//! a waiting one it says why.
//!
//! The list is read off the UI thread (it asks the code host).

use std::path::{Path, PathBuf};
use std::sync::mpsc;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Stylize;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::board::look;
use crate::next::{Item, NextState};

/// One repository's list (named in a workspace), or why it could not be read.
pub type Loaded = Vec<(Option<String>, Result<Vec<Item>, String>)>;

/// One issue on the tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueRow {
    /// Its repository, in a workspace.
    pub repo: Option<String>,
    /// Its number.
    pub number: u64,
    /// Its title.
    pub title: String,
    /// Nothing stands in its way.
    pub ready: bool,
    /// Why it stands where it does: "ready", "blocked by #4".
    pub why: String,
}

impl IssueRow {
    fn label(&self) -> String {
        match &self.repo {
            Some(r) => format!("{r} #{}", self.number),
            None => format!("#{}", self.number),
        }
    }
}

/// What Enter on the selected issue does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Enter {
    /// Start a cook of `what` (`#12`), in `repo` in a workspace (given
    /// apart, so any folder name works).
    Cook { repo: Option<String>, what: String },
    /// Start nothing; say why it waits.
    Waits(String),
}

/// The issues of `loaded` as rows, ready first (each group keeps the order
/// `kitchn next` gives), and what could not be read.
#[must_use]
pub fn rows(loaded: Loaded) -> (Vec<IssueRow>, Vec<String>) {
    let mut rows = Vec::new();
    let mut errors = Vec::new();
    for (repo, items) in loaded {
        match items {
            Ok(items) => rows.extend(items.iter().map(|i| IssueRow {
                repo: repo.clone(),
                number: i.number(),
                title: i.title().to_owned(),
                ready: i.state() == NextState::Ready,
                why: i.why().to_owned(),
            })),
            Err(e) => errors.push(match repo {
                Some(r) => format!("{r}: {e}"),
                None => e,
            }),
        }
    }
    // Stable: the order within each group stays.
    rows.sort_by_key(|r| !r.ready);
    (rows, errors)
}

/// Reads `kitchn next`'s list for the project at `root`: each repository's
/// in a workspace.
fn read(root: &Path, workspace: bool) -> Loaded {
    let one = |dir: &Path| crate::next::items(dir).map_err(|e| format!("{e:#}"));
    if !workspace {
        return vec![(None, one(root))];
    }
    let members = crate::workspace::members(root);
    if members.is_empty() {
        return vec![(None, Err("this workspace holds no repositories".into()))];
    }
    members
        .iter()
        .map(|m| {
            let name = m
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default()
                .to_owned();
            (Some(name), one(m))
        })
        .collect()
}

/// The Issues tab's state.
#[derive(Debug, Default)]
pub struct Issues {
    rows: Vec<IssueRow>,
    errors: Vec<String>,
    selected: usize,
    /// The list being read.
    rx: Option<mpsc::Receiver<Loaded>>,
    /// A list has been read once.
    loaded: bool,
    /// The list read last has been drawn: until then Enter does nothing,
    /// so it never acts on an issue the owner has not seen.
    drawn: std::cell::Cell<bool>,
    /// Where the last draw put each issue's row, for taps.
    hits: std::cell::RefCell<Vec<(Rect, usize)>>,
}

impl Issues {
    /// Starts reading the list for the project at `root`.
    pub fn load(&mut self, root: PathBuf, workspace: bool) {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(read(&root, workspace));
        });
        self.rx = Some(rx);
    }

    /// Whether the list has been read or is being read.
    #[must_use]
    pub const fn started(&self) -> bool {
        self.loaded || self.rx.is_some()
    }

    /// Whether the list is being read.
    #[must_use]
    pub const fn loading(&self) -> bool {
        self.rx.is_some()
    }

    /// Takes the list once it is read.
    pub fn receive(&mut self) {
        let Some(rx) = &self.rx else { return };
        match rx.try_recv() {
            Ok(loaded) => {
                self.take(loaded);
                self.rx = None;
            }
            Err(mpsc::TryRecvError::Empty) => {}
            Err(mpsc::TryRecvError::Disconnected) => {
                self.errors = vec!["the issue reader stopped".into()];
                self.rx = None;
            }
        }
    }

    /// Shows `loaded`, keeping the selection in range.
    pub fn take(&mut self, loaded: Loaded) {
        (self.rows, self.errors) = rows(loaded);
        self.loaded = true;
        self.drawn.set(false);
        self.selected = self.selected.min(self.rows.len().saturating_sub(1));
    }

    /// How many issues are ready, once read.
    #[must_use]
    pub fn ready(&self) -> Option<usize> {
        self.loaded
            .then(|| self.rows.iter().filter(|r| r.ready).count())
    }

    /// Whether the last read failed, in whole or for one repository of a
    /// workspace: its count is then not the whole story.
    #[must_use]
    pub fn failed(&self) -> bool {
        !self.errors.is_empty()
    }

    /// How many issues are listed.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.rows.len()
    }

    /// Whether the selected issue is ready; None when there is none or
    /// the list is not drawn yet.
    #[must_use]
    pub fn selected_ready(&self) -> Option<bool> {
        self.shown().map(|r| r.ready)
    }

    /// The selected issue, once the list holding it has been drawn.
    fn shown(&self) -> Option<&IssueRow> {
        self.drawn
            .get()
            .then(|| self.rows.get(self.selected))
            .flatten()
    }

    pub fn down(&mut self) {
        self.selected = self
            .selected
            .saturating_add(1)
            .min(self.rows.len().saturating_sub(1));
    }

    pub const fn up(&mut self) {
        self.selected = self.selected.saturating_sub(1);
    }

    /// A tap at a cell: selects the issue drawn there, and does nothing
    /// more. True when an issue was selected.
    pub fn tap(&mut self, column: u16, row: u16) -> bool {
        let at = ratatui::layout::Position::new(column, row);
        let hit = self
            .hits
            .borrow()
            .iter()
            .find(|(r, _)| r.contains(at))
            .map(|(_, i)| *i);
        hit.is_some_and(|i| {
            self.selected = i;
            true
        })
    }

    /// What Enter does on the selected issue; nothing before it is drawn.
    #[must_use]
    pub fn enter(&self) -> Option<Enter> {
        let r = self.shown()?;
        Some(if r.ready {
            Enter::Cook {
                repo: r.repo.clone(),
                what: format!("#{}", r.number),
            }
        } else {
            Enter::Waits(format!("{} waits: {}", r.label(), r.why))
        })
    }

    /// Draws the tab: the list beside the selected issue, or a line
    /// saying why there is none.
    pub fn draw(&self, frame: &mut Frame, area: Rect, project: bool) {
        let panes = look::panes(area, self.rows.len() + 6);
        let list = panes.list;
        let lines = self.lines(project, usize::from(list.width));
        // Scroll so the selected row is on screen.
        let at = lines
            .iter()
            .position(|(row, _)| *row == Some(self.selected))
            .unwrap_or(0);
        let room = usize::from(list.height).max(1);
        let first = at.saturating_sub(room - 1);
        *self.hits.borrow_mut() = lines
            .iter()
            .skip(first)
            .take(room)
            .enumerate()
            .filter_map(|(y, (row, _))| {
                let y = u16::try_from(y).ok()?;
                Some((Rect::new(list.x, list.y + y, list.width, 1), (*row)?))
            })
            .collect();
        let shown: Vec<Line> = lines.into_iter().skip(first).map(|(_, l)| l).collect();
        // Every line fits the width: one line is one screen row, so the
        // scroll above keeps the selected issue on screen.
        frame.render_widget(Paragraph::new(shown), list);
        panes.rule(frame);
        if project && let Some(r) = self.rows.get(self.selected) {
            frame.render_widget(
                Paragraph::new(detail_lines(r, usize::from(panes.detail.width))),
                panes.detail,
            );
        }
        if project && !self.rows.is_empty() && list.height > 0 {
            self.drawn.set(true);
        }
    }

    /// The list's lines, each with the row it shows, if any.
    fn lines(&self, project: bool, width: usize) -> Vec<(Option<usize>, Line<'static>)> {
        let mut out = Vec::new();
        if !project {
            for l in wrap(
                "Issues are listed per project: kitchn board <project>",
                width,
            ) {
                out.push((None, Line::from(Span::styled(l, look::quiet()))));
            }
            return out;
        }
        if self.loading() {
            out.push((
                None,
                Line::from(Span::styled(cut("reading issues…", width), look::quiet())),
            ));
        }
        for e in &self.errors {
            for l in wrap(&format!("can't read issues: {e}"), width) {
                out.push((None, Line::from(l).fg(look::BAD)));
            }
        }
        if self.loaded && self.rows.is_empty() && self.errors.is_empty() {
            out.push((
                None,
                Line::from(Span::styled(cut("No open issues.", width), look::quiet())),
            ));
        }
        let ready = self.rows.iter().filter(|r| r.ready).count();
        let mut heading = None;
        for (i, r) in self.rows.iter().enumerate() {
            if heading != Some(r.ready) {
                if heading.is_some() {
                    out.push((None, Line::raw("")));
                }
                heading = Some(r.ready);
                out.push((
                    None,
                    if r.ready {
                        look::heading("READY TO COOK", ready, look::GOOD, width)
                    } else {
                        look::heading("WAITING", self.rows.len() - ready, look::ASK, width)
                    },
                ));
            }
            out.push((Some(i), row_line(r, i == self.selected, width)));
        }
        out
    }
}

/// One issue on one line of `width` columns: its number (and repository
/// in a workspace) and title, cut with "…" to fit.
fn row_line(r: &IssueRow, on: bool, width: usize) -> Line<'static> {
    let room = width.saturating_sub(2);
    // A long repository name gives way; the number stays whole.
    let number = format!("#{}", r.number);
    let label = match &r.repo {
        Some(repo) => {
            let repo_room = (room / 3).saturating_sub(cols(&number) + 1);
            format!("{} {number}", cut(repo, repo_room))
        }
        None => number,
    };
    let label = pad(&label, cols(&label).max(5.min(room / 3)));
    let title_room = room.saturating_sub(cols(&label) + 2);
    let title = Span::from(cut(&r.title, title_room));
    Line::from(vec![
        look::marker(on),
        Span::styled(format!("{label}  "), look::quiet()),
        if on {
            title.bold().fg(look::ACCENT)
        } else {
            title
        },
    ])
}

/// The selected issue at `width` columns: its title, where it stands and
/// why, and what Enter does on it.
fn detail_lines(r: &IssueRow, width: usize) -> Vec<Line<'static>> {
    let label = |l: &str| Span::styled(format!("{l:<10}"), look::quiet());
    let room = width.saturating_sub(10);
    let mut lines: Vec<Line> = look::wrapped(&format!("{}  {}", r.label(), r.title), width)
        .into_iter()
        .map(|l| Line::from(l).bold())
        .collect();
    lines.push(Line::default());
    lines.push(Line::from(vec![
        label("state"),
        if r.ready {
            Span::from("ready to cook").fg(look::GOOD)
        } else {
            Span::from("waiting").fg(look::ASK)
        },
    ]));
    lines.push(Line::from(vec![
        label("why"),
        Span::from(cut(&r.why, room)),
    ]));
    lines.push(Line::default());
    let enter = if r.ready {
        format!(" starts a cook on {}", r.label())
    } else {
        " says why it waits".to_owned()
    };
    lines.push(Line::from(vec![
        Span::from("⏎").fg(look::ACCENT).bold(),
        Span::styled(cut(&enter, width.saturating_sub(2)), look::quiet()),
    ]));
    lines
}

/// `text` broken into lines of at most `width` columns.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines = vec![String::new()];
    let mut used = 0;
    for ch in text.chars() {
        let w = cols(ch.encode_utf8(&mut [0; 4]));
        if used + w > width.max(1) {
            lines.push(String::new());
            used = 0;
        }
        used += w;
        if let Some(last) = lines.last_mut() {
            last.push(ch);
        }
    }
    lines
}

/// How many terminal columns `text` takes (a CJK character takes two).
fn cols(text: &str) -> usize {
    Line::raw(text).width()
}

/// `text` padded with spaces to `room` columns.
fn pad(text: &str, room: usize) -> String {
    format!("{text}{}", " ".repeat(room.saturating_sub(cols(text))))
}

/// `text` cut to `room` columns, ending in "…" when cut.
fn cut(text: &str, room: usize) -> String {
    if cols(text) <= room {
        return text.to_owned();
    }
    let mut s = String::new();
    let mut used = 1;
    for ch in text.chars() {
        let w = cols(ch.encode_utf8(&mut [0; 4]));
        if used + w > room {
            break;
        }
        used += w;
        s.push(ch);
    }
    if room > 0 {
        s.push('…');
    }
    s
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::next::{Issue, PullRequest, classify};

    /// `kitchn next`'s list for a fixture: #1 tracks #2 and #3, #4 is
    /// blocked by #9, #5 is ready, #7 has a pull request.
    pub fn fixture() -> Vec<Item> {
        let issues: Vec<Issue> = serde_json::from_value(serde_json::json!([
            {"number": 1, "title": "plan", "subIssues": {"nodes": [
                {"number": 2, "state": "CLOSED"}, {"number": 3, "state": "OPEN"}]}},
            {"number": 4, "title": "needs the API", "blockedBy": {"nodes": [
                {"number": 9, "state": "OPEN"}]}},
            {"number": 5, "title": "fix login"},
            {"number": 7, "title": "has a PR"},
            {"number": 3, "title": "part of the plan", "parent": {"number": 1}},
        ]))
        .unwrap_or_else(|e| unreachable!("{e}"));
        let prs: Vec<PullRequest> = serde_json::from_value(serde_json::json!([
            {"number": 70, "isDraft": false,
             "closingIssuesReferences": {"nodes": [{"number": 7}]}}
        ]))
        .unwrap_or_else(|e| unreachable!("{e}"));
        classify(&issues, &prs, &[], &std::collections::BTreeMap::new())
    }

    fn numbers(rows: &[IssueRow]) -> Vec<String> {
        rows.iter().map(IssueRow::label).collect()
    }

    fn cook(repo: Option<&str>, what: &str) -> Enter {
        Enter::Cook {
            repo: repo.map(str::to_owned),
            what: what.into(),
        }
    }

    #[test]
    fn ready_issues_come_first_with_their_reason() {
        let (rows, errors) = rows(vec![(None, Ok(fixture()))]);
        assert!(errors.is_empty());
        assert_eq!(numbers(&rows), ["#3", "#5", "#4", "#7", "#1"]);
        assert!(rows[0].ready && rows[1].ready && !rows[2].ready);
        assert_eq!(rows[0].why, "ready · part of #1");
        assert_eq!(rows[2].why, "blocked by #9");
        assert_eq!(rows[3].why, "PR #70 open");
    }

    #[test]
    fn a_workspace_names_each_repository_and_its_errors() {
        let (shown, errors) = rows(vec![
            (Some("api".into()), Ok(fixture())),
            (
                Some("web".into()),
                Err("could not read issues for o/web".into()),
            ),
        ]);
        assert_eq!(
            shown.first().map(IssueRow::label).as_deref(),
            Some("api #3")
        );
        assert_eq!(errors, ["web: could not read issues for o/web"]);
        let (none, errors) = rows(Vec::new());
        assert!(none.is_empty() && errors.is_empty());
    }

    /// `tab` drawn at `width` x `height`, as text.
    fn drawn(tab: &Issues, width: u16, height: u16) -> Vec<String> {
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height))
            .unwrap_or_else(|e| unreachable!("{e}"));
        term.draw(|f| tab.draw(f, f.area(), true))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let buf = term.backend().buffer();
        (0..buf.area.height)
            .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect())
            .collect()
    }

    #[test]
    fn enter_does_nothing_until_the_list_is_drawn() {
        let mut tab = Issues::default();
        tab.take(vec![(None, Ok(fixture()))]);
        assert_eq!(tab.enter(), None);
        assert_eq!(tab.selected_ready(), None);
        drawn(&tab, 60, 20);
        assert_eq!(tab.enter(), Some(cook(None, "#3")));
        // A fresh list waits for its own drawing.
        tab.take(vec![(None, Ok(fixture()))]);
        assert_eq!(tab.enter(), None);
    }

    #[test]
    fn enter_cooks_a_ready_issue_and_explains_a_waiting_one() {
        let mut tab = Issues::default();
        assert_eq!(tab.enter(), None);
        tab.take(vec![(None, Ok(fixture()))]);
        drawn(&tab, 60, 20);
        assert_eq!(tab.enter(), Some(cook(None, "#3")));
        tab.down();
        tab.down();
        assert_eq!(tab.selected_ready(), Some(false));
        assert_eq!(
            tab.enter(),
            Some(Enter::Waits("#4 waits: blocked by #9".into()))
        );
        // Past the end it stays on the last row.
        for _ in 0..9 {
            tab.down();
        }
        assert_eq!(
            tab.enter(),
            Some(Enter::Waits("#1 waits: tracking issue: 1/2 done".into()))
        );
        tab.up();
        assert_eq!(
            tab.enter(),
            Some(Enter::Waits("#7 waits: PR #70 open".into()))
        );
    }

    #[test]
    fn a_failed_read_shows_in_the_tab() {
        let mut tab = Issues::default();
        tab.take(vec![(None, Err("gh: not logged in".into()))]);
        let text: Vec<String> = tab
            .lines(true, 60)
            .iter()
            .map(|(_, l)| l.to_string())
            .collect();
        assert_eq!(text, ["can't read issues: gh: not logged in"]);
        assert_eq!(tab.enter(), None);
        assert!(tab.failed());
        // A partial read of a workspace fails too: one repository is missing.
        let mut partial = Issues::default();
        partial.take(vec![
            (Some("api".into()), Ok(fixture())),
            (Some("web".into()), Err("gh: not logged in".into())),
        ]);
        assert!(partial.failed());
        let mut fine = Issues::default();
        fine.take(vec![(None, Ok(fixture()))]);
        assert!(!fine.failed());
        assert!(!Issues::default().failed());
    }

    #[test]
    fn rows_fit_their_width() {
        let mut tab = Issues::default();
        tab.take(vec![(None, Ok(fixture()))]);
        for width in [20, 60, 100] {
            for (_, l) in tab.lines(true, width) {
                assert!(l.width() <= width, "{width}: {l}");
            }
        }
        assert_eq!(cut("abcdef", 4), "abc…");
        assert_eq!(cut("abc", 0), "");
        assert_eq!(cut("abc", 3), "abc");
        // Wide characters count two columns each.
        assert_eq!(cut("漢字漢字", 5), "漢字…");
        assert_eq!(cols(&pad("漢字", 6)), 6);
    }

    fn wide(n: u64) -> Item {
        let issues: Vec<Issue> = serde_json::from_value(serde_json::json!([
            {"number": n, "title": "漢字".repeat(20)}
        ]))
        .unwrap_or_else(|e| unreachable!("{e}"));
        classify(&issues, &[], &[], &std::collections::BTreeMap::new())
            .into_iter()
            .next()
            .unwrap_or_else(|| unreachable!())
    }

    #[test]
    fn wide_titles_fit_and_the_selection_stays_on_screen() {
        let mut tab = Issues::default();
        tab.take(vec![(None, Ok((1..=12).map(wide).collect()))]);
        for _ in 0..11 {
            tab.down();
        }
        let text = drawn(&tab, 60, 10);
        assert!(text.iter().any(|l| l.contains("▌#12")), "{text:#?}");
        for (_, l) in tab.lines(true, 56) {
            assert!(l.width() <= 56, "{l}");
        }
    }

    #[test]
    fn long_repository_names_and_errors_keep_one_issue_per_line() {
        let long = "a-repository-name-far-longer-than-any-narrow-pane-could-show";
        let mut tab = Issues::default();
        tab.take(vec![
            (Some("web".into()), Err("x".repeat(300))),
            (Some(long.into()), Ok((1..=12).map(wide).collect())),
        ]);
        for _ in 0..11 {
            tab.down();
        }
        let text = drawn(&tab, 60, 12);
        let last = text
            .iter()
            .find(|l| l.contains('▌'))
            .unwrap_or_else(|| unreachable!("{text:#?}"));
        assert!(last.contains("#12"), "{text:#?}");
        for width in [10, 20, 56, 96] {
            for (_, l) in tab.lines(true, width) {
                assert!(l.width() <= width, "{width}: {l}");
            }
        }
        assert_eq!(wrap("abcdef", 4), ["abcd", "ef"]);
        assert_eq!(wrap("", 4), [""]);
    }

    #[test]
    fn a_workspace_issue_names_its_repository_apart() {
        let mut tab = Issues::default();
        tab.take(vec![(Some("api service".into()), Ok(fixture()))]);
        drawn(&tab, 60, 20);
        assert_eq!(tab.enter(), Some(cook(Some("api service"), "#3")));
    }
}
