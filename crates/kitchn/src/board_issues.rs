//! The board's Issues tab: what `kitchn next` lists for the project, ready
//! issues first. Enter on a ready one cooks it; on a waiting one it says why.
//!
//! The list is read off the UI thread (it asks the code host).

use std::path::{Path, PathBuf};
use std::sync::mpsc;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Paragraph, Wrap};

use crate::next::{Item, NextState};

/// One repository's list (named in a workspace), or why it could not be read.
pub type Loaded = Vec<(Option<String>, Result<Vec<Item>, String>)>;

/// One issue on the tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueRow {
    /// Its repository, in a workspace.
    repo: Option<String>,
    number: u64,
    title: String,
    ready: bool,
    /// Why it stands where it does: "ready", "blocked by #4".
    why: String,
}

impl IssueRow {
    /// What `kitchn cook` takes to cook it: `#12`, or `api: #12` in a
    /// workspace, as the new-cook line takes it.
    #[must_use]
    pub fn cook_text(&self) -> String {
        match &self.repo {
            Some(r) => format!("{r}: #{}", self.number),
            None => format!("#{}", self.number),
        }
    }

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
    /// Start a cook with this text.
    Cook(String),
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
        self.selected = self.selected.min(self.rows.len().saturating_sub(1));
    }

    /// How many issues are ready, once read.
    #[must_use]
    pub fn ready(&self) -> Option<usize> {
        self.loaded
            .then(|| self.rows.iter().filter(|r| r.ready).count())
    }

    /// Whether the selected issue is ready; None when there is none.
    #[must_use]
    pub fn selected_ready(&self) -> Option<bool> {
        self.rows.get(self.selected).map(|r| r.ready)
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

    /// What Enter does on the selected issue.
    #[must_use]
    pub fn enter(&self) -> Option<Enter> {
        let r = self.rows.get(self.selected)?;
        Some(if r.ready {
            Enter::Cook(r.cook_text())
        } else {
            Enter::Waits(format!("{} waits: {}", r.label(), r.why))
        })
    }

    /// The tab: a loading line, errors, then ready and waiting issues.
    /// `project` is false on the all-projects board.
    pub fn draw(&self, frame: &mut Frame, area: Rect, project: bool) {
        let ready = self.rows.iter().filter(|r| r.ready).count();
        let waiting = self.rows.len() - ready;
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .padding(ratatui::widgets::Padding::new(1, 1, 1, 0))
            .title(format!(" Ready {ready} · Waiting {waiting} "));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let lines = self.lines(project, usize::from(inner.width));
        // Scroll so the selected row is on screen.
        let at = lines
            .iter()
            .position(|(row, _)| *row == Some(self.selected))
            .unwrap_or(0);
        let room = usize::from(inner.height).max(1);
        let first = at.saturating_sub(room - 1);
        let shown: Vec<Line> = lines.into_iter().skip(first).map(|(_, l)| l).collect();
        // Rows fit the width already; only a long error wraps.
        frame.render_widget(Paragraph::new(shown).wrap(Wrap { trim: false }), inner);
    }

    /// The tab's lines, each with the row it shows, if any.
    fn lines(&self, project: bool, width: usize) -> Vec<(Option<usize>, Line<'static>)> {
        let mut out = Vec::new();
        if !project {
            out.push((
                None,
                Line::from("Issues are listed per project: kitchn board <project>").dim(),
            ));
            return out;
        }
        if self.loading() {
            out.push((None, Line::from("reading issues…").dim()));
        }
        for e in &self.errors {
            out.push((None, Line::from(format!("can't read issues: {e}")).red()));
        }
        if self.loaded && self.rows.is_empty() && self.errors.is_empty() {
            out.push((None, Line::from("No open issues.").dim()));
        }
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
                        Line::from("ready to cook").bold().green()
                    } else {
                        Line::from("waiting").bold().yellow()
                    },
                ));
            }
            out.push((Some(i), row_line(r, i == self.selected, width)));
        }
        out
    }
}

/// One issue: its number, title and reason, cut to `width`.
fn row_line(r: &IssueRow, on: bool, width: usize) -> Line<'static> {
    let bar = if on {
        Span::from("▌ ").fg(Color::Cyan)
    } else {
        Span::from("  ")
    };
    let label = format!("{:<7}", r.label());
    let why_room = r.why.chars().count().min(width * 2 / 5);
    let title_room = width.saturating_sub(2 + label.chars().count() + 2 + why_room);
    let title = format!("{:<title_room$}", cut(&r.title, title_room));
    let title = if on {
        Span::from(title).bold().fg(Color::Cyan)
    } else {
        Span::from(title)
    };
    let why = Span::from(format!("  {}", cut(&r.why, why_room)));
    Line::from(vec![
        bar,
        Span::from(label).dim(),
        title,
        if r.ready { why.dim() } else { why.yellow() },
    ])
}

/// `text` cut to `room` characters, ending in "…" when cut.
fn cut(text: &str, room: usize) -> String {
    if text.chars().count() <= room {
        return text.to_owned();
    }
    if room == 0 {
        return String::new();
    }
    let mut s: String = text.chars().take(room - 1).collect();
    s.push('…');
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
        rows.iter().map(IssueRow::cook_text).collect()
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
            shown.first().map(IssueRow::cook_text).as_deref(),
            Some("api: #3")
        );
        assert_eq!(errors, ["web: could not read issues for o/web"]);
        let (none, errors) = rows(Vec::new());
        assert!(none.is_empty() && errors.is_empty());
    }

    #[test]
    fn enter_cooks_a_ready_issue_and_explains_a_waiting_one() {
        let mut tab = Issues::default();
        assert_eq!(tab.enter(), None);
        tab.take(vec![(None, Ok(fixture()))]);
        assert_eq!(tab.enter(), Some(Enter::Cook("#3".into())));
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
        assert_eq!(tab.ready(), Some(0));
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
    }
}
