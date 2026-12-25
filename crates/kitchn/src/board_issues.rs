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

/// One repository's list (named in a workspace), or why it was not read.
pub type Loaded = Vec<(Option<String>, Result<Vec<Item>, Unread>)>;

/// Why a repository's issues are not on the board.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unread {
    /// It has none to list (no remote, or a code host whose issues kitchn
    /// does not list): said quietly, not a failure.
    Nothing(String),
    /// The read failed, or a remote names no code host kitchn could find:
    /// the reason, with the fix when there is one.
    Failed(String),
}

impl Unread {
    /// The reading of `kitchn next`'s error: no remote, or a host whose
    /// issues are not listed, is nothing to list; anything else failed,
    /// with its reason.
    fn of(e: &anyhow::Error) -> Self {
        match e.downcast_ref::<crate::next::NotListed>() {
            Some(crate::next::NotListed::NoRemote | crate::next::NotListed::Host(_)) => {
                Self::Nothing(e.to_string())
            }
            Some(
                crate::next::NotListed::NoOrigin(_)
                | crate::next::NotListed::NoCodeHost(_)
                | crate::next::NotListed::UnknownHost(_)
                | crate::next::NotListed::UnreadableOrigin(_),
            )
            | None => Self::Failed(format!("{e:#}")),
        }
    }
}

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
    /// The open pull request that closes it: `a` adopts it.
    pub pr: Option<u64>,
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

/// What [`rows`] makes of a read: the issues, the failures and the quiet
/// notes (one line per reason).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Read {
    /// The issues, ready first.
    pub rows: Vec<IssueRow>,
    /// Why some could not be read.
    pub errors: Vec<String>,
    /// Repositories with nothing to list, and why.
    pub notes: Vec<String>,
}

/// The issues of `loaded` as rows, ready first (each group keeps the order
/// `kitchn next` gives), what could not be read, and what has nothing to
/// list. Repositories of a workspace with the same reason share one line.
#[must_use]
pub fn rows(loaded: Loaded) -> Read {
    let mut rows = Vec::new();
    let mut errors = Vec::new();
    let mut notes = Vec::new();
    for (repo, items) in loaded {
        match items {
            Ok(items) => rows.extend(items.iter().map(|i| IssueRow {
                repo: repo.clone(),
                number: i.number(),
                title: i.title().to_owned(),
                ready: i.state() == NextState::Ready,
                why: i.why().to_owned(),
                pr: i.pr(),
            })),
            Err(Unread::Failed(e)) => errors.push((repo, e)),
            Err(Unread::Nothing(e)) => notes.push((repo, e)),
        }
    }
    // Stable: the order within each group stays.
    rows.sort_by_key(|r| !r.ready);
    Read {
        rows,
        errors: grouped(errors),
        notes: grouped(notes),
    }
}

/// One line per reason, in the order first seen: `repo: reason` for one
/// repository, `N repositories: reason` for several, the reason alone
/// outside a workspace.
fn grouped(reasons: Vec<(Option<String>, String)>) -> Vec<String> {
    let mut by: Vec<(String, Vec<Option<String>>)> = Vec::new();
    for (repo, why) in reasons {
        match by.iter_mut().find(|(w, _)| *w == why) {
            Some((_, repos)) => repos.push(repo),
            None => by.push((why, vec![repo])),
        }
    }
    by.into_iter()
        .map(|(why, repos)| match repos.as_slice() {
            [None] => why,
            [Some(r)] => format!("{r}: {why}"),
            _ => format!("{} repositories: {why}", repos.len()),
        })
        .collect()
}

/// Reads `kitchn next`'s list for the project at `root`: each repository's
/// in a workspace.
fn read(root: &Path, workspace: bool) -> Loaded {
    let one = |dir: &Path| crate::next::items(dir).map_err(|e| Unread::of(&e));
    if !workspace {
        return vec![(None, one(root))];
    }
    let members = crate::workspace::members(root);
    if members.is_empty() {
        return vec![(
            None,
            Err(Unread::Failed(
                "this workspace holds no repositories".into(),
            )),
        )];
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
    /// Repositories with nothing to list (no remote), and why.
    notes: Vec<String>,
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
        Read {
            rows: self.rows,
            errors: self.errors,
            notes: self.notes,
        } = rows(loaded);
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

    /// What `a` adopts: the selected issue's open pull request (with its
    /// repository, in a workspace), or why there is none; nothing before
    /// the list is drawn.
    #[must_use]
    pub fn adopt(&self) -> Option<Result<(Option<String>, u64), String>> {
        let r = self.shown()?;
        Some(match r.pr {
            Some(n) => Ok((r.repo.clone(), n)),
            None => Err(format!("{} has no open pull request to adopt", r.label())),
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
        for n in &self.notes {
            for l in wrap(&format!("no issues here: {n}"), width) {
                out.push((None, Line::from(Span::styled(l, look::quiet()))));
            }
        }
        if self.loaded && self.rows.is_empty() && self.errors.is_empty() && self.notes.is_empty() {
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
    if let Some(n) = r.pr {
        let adopt = format!(" adopts PR #{n} as a task (kitchn adopt)");
        lines.push(Line::from(vec![
            Span::from("a").fg(look::ACCENT).bold(),
            Span::styled(cut(&adopt, width.saturating_sub(2)), look::quiet()),
        ]));
    }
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
        let Read {
            rows,
            errors,
            notes,
        } = rows(vec![(None, Ok(fixture()))]);
        assert!(errors.is_empty() && notes.is_empty());
        assert_eq!(numbers(&rows), ["#3", "#5", "#4", "#7", "#1"]);
        assert!(rows[0].ready && rows[1].ready && !rows[2].ready);
        assert_eq!(rows[0].why, "ready · part of #1");
        assert_eq!(rows[2].why, "blocked by #9");
        assert_eq!(rows[3].why, "PR #70 open");
    }

    #[test]
    fn a_workspace_names_each_repository_and_its_errors() {
        let Read {
            rows: shown,
            errors,
            ..
        } = rows(vec![
            (Some("api".into()), Ok(fixture())),
            (
                Some("web".into()),
                Err(Unread::Failed("could not read issues for o/web".into())),
            ),
        ]);
        assert_eq!(
            shown.first().map(IssueRow::label).as_deref(),
            Some("api #3")
        );
        assert_eq!(errors, ["web: could not read issues for o/web"]);
        assert_eq!(rows(Vec::new()), Read::default());
    }

    #[test]
    fn a_checkout_without_a_remote_is_quiet_not_failed() {
        let why = crate::next::NotListed::NoRemote;
        let unread = Unread::of(&anyhow::Error::new(why));
        assert_eq!(
            unread,
            Unread::Nothing("no remote: git only, no issues to list".into())
        );
        let mut tab = Issues::default();
        tab.take(vec![(None, Err(unread))]);
        assert!(!tab.failed(), "no '!' on the board");
        let text: Vec<String> = tab
            .lines(true, 60)
            .iter()
            .map(|(_, l)| l.to_string())
            .collect();
        assert_eq!(
            text,
            ["no issues here: no remote: git only, no issues to list"]
        );
    }

    #[test]
    fn a_read_kitchn_cannot_make_says_why_in_one_line() {
        for (why, line) in [
            (
                crate::next::NotListed::UnknownHost("gh-work".into()),
                "origin's host gh-work is not GitHub, GitLab or Azure DevOps to kitchn",
            ),
            (
                crate::next::NotListed::NoOrigin(vec!["upstream".into()]),
                "no remote named origin (only upstream): kitchn reads issues from origin",
            ),
        ] {
            let unread = Unread::of(&anyhow::Error::new(why));
            assert_eq!(unread, Unread::Failed(line.into()));
            let mut tab = Issues::default();
            tab.take(vec![(None, Err(unread))]);
            assert!(tab.failed());
            let text: Vec<String> = tab
                .lines(true, 120)
                .iter()
                .map(|(_, l)| l.to_string())
                .collect();
            assert_eq!(text, [format!("can't read issues: {line}")]);
        }
        // Any other failure keeps its cause chain.
        let gh = anyhow::anyhow!("gh: not logged in").context("reading o/web");
        assert_eq!(
            Unread::of(&gh),
            Unread::Failed("reading o/web: gh: not logged in".into())
        );
    }

    #[test]
    fn a_workspace_gives_each_reason_one_line() {
        let host = || {
            Err(Unread::Failed(
                "Azure DevOps issues are not listed yet".into(),
            ))
        };
        let read = rows(vec![
            (Some("a".into()), host()),
            (Some("b".into()), host()),
            (
                Some("c".into()),
                Err(Unread::Failed("gh: not logged in".into())),
            ),
            (Some("d".into()), Err(Unread::Nothing("no remote".into()))),
            (Some("e".into()), host()),
        ]);
        assert_eq!(
            read.errors,
            [
                "3 repositories: Azure DevOps issues are not listed yet",
                "c: gh: not logged in"
            ]
        );
        assert_eq!(read.notes, ["d: no remote"]);
        assert_eq!(read.rows, [] as [IssueRow; 0]);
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
    fn an_unsupported_host_is_said_and_is_not_a_failure() {
        let text = |tab: &Issues| {
            tab.lines(true, 400)
                .into_iter()
                .map(|(_, l)| l.to_string())
                .collect::<Vec<_>>()
                .join("\n")
        };
        let mut tab = Issues::default();
        let lab = crate::next::NotListed::Host("GitLab");
        tab.take(vec![(None, Err(Unread::of(&anyhow::Error::new(lab))))]);
        assert!(!tab.failed(), "no '!' on the board");
        assert_eq!(
            text(&tab),
            "no issues here: issues not supported for this host (GitLab): cook one by number"
        );
        // A host that could have issues once fixed is a failure, with the fix.
        let mut tab = Issues::default();
        let why = crate::next::NotListed::NoCodeHost(
            "git.example.org is not github.com, nor a GitLab glab is logged in to: if it is one, glab auth login --hostname git.example.org".into(),
        );
        tab.take(vec![(None, Err(Unread::of(&anyhow::Error::new(why))))]);
        assert!(tab.failed());
        let screen = text(&tab);
        assert!(
            screen.starts_with("can't read issues: no code host, so no issues: git.example.org")
                && screen.ends_with("glab auth login --hostname git.example.org"),
            "{screen}"
        );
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
    fn a_adopts_the_pull_request_of_an_issue_that_has_one() {
        let mut tab = Issues::default();
        tab.take(vec![(Some("api".into()), Ok(fixture()))]);
        // Nothing before the list is drawn.
        assert_eq!(tab.adopt(), None);
        let first = drawn(&tab, 70, 20);
        assert_eq!(
            tab.adopt(),
            Some(Err("api #3 has no open pull request to adopt".into()))
        );
        assert!(!first.iter().any(|l| l.contains("adopts PR")), "{first:#?}");
        // #7, the last but one, has PR #70.
        for _ in 0..9 {
            tab.down();
        }
        tab.up();
        let shown = drawn(&tab, 70, 20);
        assert_eq!(tab.adopt(), Some(Ok((Some("api".into()), 70))));
        assert!(
            shown
                .iter()
                .any(|l| l.contains("a adopts PR #70 as a task")),
            "{shown:#?}"
        );
    }

    #[test]
    fn a_failed_read_shows_in_the_tab() {
        let mut tab = Issues::default();
        tab.take(vec![(
            None,
            Err(Unread::Failed("gh: not logged in".into())),
        )]);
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
            (
                Some("web".into()),
                Err(Unread::Failed("gh: not logged in".into())),
            ),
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
            (Some("web".into()), Err(Unread::Failed("x".repeat(300)))),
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
