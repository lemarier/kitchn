//! How kitchn's commands talk to a person: a summary line first, aligned
//! columns, relative ages, `~` for the home folder, titles cut to the
//! terminal's width, and the next step last.
//!
//! Colour and glyphs only on a terminal with `NO_COLOR` unset: into a pipe
//! the same words come out plain, so scripts and agents read stable text.
//! Colour never carries a meaning alone; a glyph or a word says it too.

use std::fmt::Write as _;
use std::io::IsTerminal as _;
use std::path::{Path, PathBuf};

use kitchn_core::{Role, TaskMeta, TaskState};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// What a line or a cell means, which sets its colour (the board's).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    /// Waits on the owner: magenta.
    Owner,
    /// Failed or refused: red.
    Failed,
    /// At work: blue.
    Work,
    /// Done: green.
    Done,
    /// Close to a limit: yellow.
    Warn,
    /// Detail: dim.
    Dim,
    /// A heading: bold.
    Heading,
}

impl Tone {
    /// The ANSI code that starts it.
    const fn code(self) -> &'static str {
        match self {
            Self::Owner => "\x1b[35m",
            Self::Failed => "\x1b[31m",
            Self::Work => "\x1b[34m",
            Self::Done => "\x1b[32m",
            Self::Warn => "\x1b[33m",
            Self::Dim => "\x1b[2m",
            Self::Heading => "\x1b[1m",
        }
    }
}

/// A sign before a line or a row, shown only on a terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Glyph {
    /// Done, or it worked.
    Done,
    /// Failed.
    Failed,
    /// Waits on someone.
    Asks,
    /// At work.
    Working,
    /// Starting.
    Starting,
    /// A warning.
    Warn,
}

impl Glyph {
    const fn text(self) -> &'static str {
        match self {
            Self::Done => "✓",
            Self::Failed => "✗",
            Self::Asks => "?",
            Self::Working => "●",
            Self::Starting => "◌",
            Self::Warn => "!",
        }
    }

    const fn tone(self) -> Tone {
        match self {
            Self::Done => Tone::Done,
            Self::Failed => Tone::Failed,
            Self::Asks | Self::Warn => Tone::Owner,
            Self::Working | Self::Starting => Tone::Work,
        }
    }

    /// The sign and tone of a task's state.
    pub const fn of_state(state: &TaskState) -> Self {
        match state {
            TaskState::Working => Self::Working,
            TaskState::Starting => Self::Starting,
            TaskState::Done => Self::Done,
            TaskState::Failed => Self::Failed,
            TaskState::Blocked(_) => Self::Asks,
        }
    }
}

/// Whether output may carry colour and glyphs: only on a terminal, and only
/// when `NO_COLOR` is unset or empty (<https://no-color.org>).
#[must_use]
pub fn fancy(terminal: bool, no_color: Option<&std::ffi::OsStr>) -> bool {
    terminal && no_color.is_none_or(std::ffi::OsStr::is_empty)
}

/// The width a table fits into a pipe: no terminal says one, and a long
/// goal must not push every other column off a line.
pub const PIPE_WIDTH: usize = 120;

/// How one command's output looks.
#[derive(Debug, Clone)]
pub struct Look {
    /// Standard output (or error) is a terminal.
    pub terminal: bool,
    /// Colour and glyphs.
    pub fancy: bool,
    /// The terminal's width; `None` in a pipe, where a table's flexible
    /// column fits [`PIPE_WIDTH`].
    pub width: Option<usize>,
    /// The home folder, shown as `~`.
    pub home: Option<PathBuf>,
    /// Now, as kitchn records times, for relative ages.
    pub now: String,
}

impl Look {
    /// For standard output, as it is now.
    #[must_use]
    pub fn stdout() -> Self {
        let terminal = std::io::stdout().is_terminal();
        Self::of(terminal)
    }

    /// For standard error, as it is now.
    #[must_use]
    pub fn stderr() -> Self {
        Self::of(std::io::stderr().is_terminal())
    }

    fn of(terminal: bool) -> Self {
        Self {
            terminal,
            fancy: fancy(terminal, std::env::var_os("NO_COLOR").as_deref()),
            width: terminal
                .then(|| crossterm::terminal::size().ok())
                .flatten()
                .map(|(w, _)| usize::from(w))
                .filter(|w| *w > 0),
            home: std::env::var_os("HOME")
                .filter(|h| !h.is_empty())
                .map(PathBuf::from),
            now: kitchn_core::now_utc(),
        }
    }

    /// Plain text as a pipe gets it, at `now`, with `home` as `~`.
    #[cfg(test)]
    pub fn plain(now: &str, home: &str) -> Self {
        Self {
            terminal: false,
            fancy: false,
            width: None,
            home: Some(PathBuf::from(home)),
            now: now.to_owned(),
        }
    }

    /// `text` in `tone`'s colour, when colour is on.
    #[must_use]
    pub fn paint(&self, tone: Tone, text: &str) -> String {
        if self.fancy && !text.is_empty() {
            format!("{}{text}\x1b[0m", tone.code())
        } else {
            text.to_owned()
        }
    }

    /// The glyph, coloured, when glyphs are on; else nothing.
    #[must_use]
    pub fn glyph(&self, g: Glyph) -> String {
        if self.fancy {
            self.paint(g.tone(), g.text())
        } else {
            String::new()
        }
    }

    /// A table cell holding the glyph, coloured; empty when glyphs are off.
    /// Its width is the glyph's, not its colour codes'.
    #[must_use]
    pub fn glyph_cell(&self, g: Glyph) -> Cell {
        if self.fancy {
            Cell::new(g.text()).tone(g.tone())
        } else {
            Cell::default()
        }
    }

    /// A summary line: the glyph, then the words.
    #[must_use]
    pub fn summary(&self, g: Glyph, text: &str) -> String {
        if self.fancy {
            format!("{} {text}", self.glyph(g))
        } else {
            text.to_owned()
        }
    }

    /// A section heading.
    #[must_use]
    pub fn section(&self, title: &str) -> String {
        self.paint(Tone::Heading, title)
    }

    /// The suggested next step: `next: <what>`.
    #[must_use]
    pub fn next(&self, what: &str) -> String {
        format!("{} {what}", self.paint(Tone::Dim, "next:"))
    }

    /// How long ago `at` (as kitchn records times) was: `now`, `4m`, `2h`,
    /// `3d`; empty when it cannot be read.
    #[must_use]
    pub fn ago(&self, at: &str) -> String {
        ago(at, &self.now)
    }

    /// `path` with the home folder as `~`.
    #[must_use]
    pub fn path(&self, path: &Path) -> String {
        tilde(path, self.home.as_deref())
    }
}

/// A report: the summary line, labelled facts in a column, then the next
/// step.
#[must_use]
pub fn report(
    look: &Look,
    glyph: Glyph,
    summary: &str,
    facts: &[(&str, String)],
    next: &str,
) -> String {
    let mut table = Table::default();
    for (label, value) in facts {
        table.row(vec![
            Cell::new(*label).tone(Tone::Dim),
            Cell::new(value.as_str()),
        ]);
    }
    let mut text = look.summary(glyph, summary);
    text.push_str("\n\n");
    for line in table.lines(look, 2) {
        text.push_str(&line);
        text.push('\n');
    }
    text.push('\n');
    text.push_str(&look.next(next));
    text.push('\n');
    text
}

/// How long before `now` `at` was: `now` under a minute, then minutes,
/// hours under two days, then days; empty when either cannot be read or
/// `at` is later.
#[must_use]
pub fn ago(at: &str, now: &str) -> String {
    let secs = |t: &str| kitchn_core::unix_nanos_from_utc(t).map(|n| n / 1_000_000_000);
    let (Some(at), Some(now)) = (secs(at), secs(now)) else {
        return String::new();
    };
    let Some(d) = now.checked_sub(at) else {
        return String::new();
    };
    match d {
        d if d < 60 => "now".into(),
        d if d < 3_600 => format!("{}m", d / 60),
        d if d < 2 * 86_400 => format!("{}h", d / 3_600),
        d => format!("{}d", d / 86_400),
    }
}

/// `path` with `home` at its start shown as `~`.
#[must_use]
pub fn tilde(path: &Path, home: Option<&Path>) -> String {
    match home.and_then(|h| path.strip_prefix(h).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".into(),
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

/// How many terminal cells `text` takes: a wide character counts two.
#[must_use]
pub fn cells(text: &str) -> usize {
    UnicodeWidthStr::width(text)
}

/// `text` in at most `width` terminal cells, ending in `…` (after no
/// space) when cut.
#[must_use]
pub fn cut(text: &str, width: usize) -> String {
    if cells(text) <= width {
        return text.to_owned();
    }
    if width == 0 {
        return String::new();
    }
    let mut kept = String::new();
    let mut used = 0;
    for c in text.chars() {
        let w = UnicodeWidthChar::width(c).unwrap_or(0);
        if used + w > width - 1 {
            break;
        }
        used += w;
        kept.push(c);
    }
    format!("{}…", kept.trim_end())
}

/// ` -C <dir>` for a suggested command when the command ran with `-C dir`
/// other than the current folder; empty otherwise.
#[must_use]
pub fn in_dir(dir: &Path) -> String {
    if dir == Path::new(".") {
        String::new()
    } else {
        let shown = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
        format!(" -C {}", shell_word(&shown.display().to_string()))
    }
}

/// `text` in at most `width` terminal cells, its middle replaced by `…`
/// when cut: `kitchen-board-r…-phase-2`.
#[must_use]
pub fn cut_middle(text: &str, width: usize) -> String {
    if cells(text) <= width {
        return text.to_owned();
    }
    if width == 0 {
        return String::new();
    }
    let room = width - 1;
    let tail_room = room / 2;
    let head = cut_cells(text.chars(), room - tail_room);
    let tail: String = cut_cells(text.chars().rev(), tail_room)
        .chars()
        .rev()
        .collect();
    format!("{head}…{tail}")
}

/// The first characters of `chars` that fit in `room` cells.
fn cut_cells(chars: impl Iterator<Item = char>, room: usize) -> String {
    let mut kept = String::new();
    let mut used = 0;
    for c in chars {
        let w = UnicodeWidthChar::width(c).unwrap_or(0);
        if used + w > room {
            break;
        }
        used += w;
        kept.push(c);
    }
    kept
}

/// `text` as one shell word: as it is when nothing in it needs quoting,
/// else in single quotes.
#[must_use]
pub fn shell_word(text: &str) -> String {
    let plain = !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-+@%:,=~".contains(c));
    if plain {
        text.to_owned()
    } else {
        format!("'{}'", text.replace('\'', "'\\''"))
    }
}

/// A cell of a [`Table`].
#[derive(Debug, Clone, Default)]
pub struct Cell {
    text: String,
    tone: Option<Tone>,
    right: bool,
}

impl Cell {
    /// Plain text.
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            ..Self::default()
        }
    }

    /// In `tone`'s colour.
    #[must_use]
    pub fn tone(mut self, tone: Tone) -> Self {
        self.tone = Some(tone);
        self
    }

    /// Right-aligned.
    #[must_use]
    pub const fn right(mut self) -> Self {
        self.right = true;
        self
    }
}

/// Rows of cells in aligned columns, two spaces apart. A column that is
/// empty in every row takes no room. One column may be named to give way:
/// when the rows are wider than the terminal its cells are cut to fit.
#[derive(Debug, Default)]
pub struct Table {
    rows: Vec<Vec<Cell>>,
    /// The column cut to the width.
    flex: Option<usize>,
    /// A column held to at most this many cells, cut in its middle.
    cap: Option<(usize, usize)>,
}

impl Table {
    /// A table whose column `flex` is cut to fit the width.
    #[must_use]
    pub fn with_flex(flex: usize) -> Self {
        Self {
            rows: Vec::new(),
            flex: Some(flex),
            cap: None,
        }
    }

    /// Holds `column` to at most `cells` cells, cutting longer text in its
    /// middle so both ends stay readable.
    #[must_use]
    pub const fn capped(mut self, column: usize, cells: usize) -> Self {
        self.cap = Some((column, cells));
        self
    }

    /// How many rows it has.
    #[must_use]
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    /// Whether it has no row.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// Adds a row.
    pub fn row(&mut self, cells: Vec<Cell>) {
        self.rows.push(cells);
    }

    /// The rows as lines, each after `indent` spaces, without trailing
    /// spaces.
    #[must_use]
    pub fn lines(&self, look: &Look, indent: usize) -> Vec<String> {
        let columns = self.rows.iter().map(Vec::len).max().unwrap_or(0);
        let mut widths: Vec<usize> = (0..columns)
            .map(|c| {
                self.rows
                    .iter()
                    .filter_map(|r| r.get(c))
                    .map(|cell| cells(&cell.text))
                    .max()
                    .unwrap_or(0)
            })
            .collect();
        if let Some((column, most)) = self.cap
            && let Some(w) = widths.get_mut(column)
        {
            *w = (*w).min(most);
        }
        if let Some(flex) = self.flex {
            let width = look.width.unwrap_or(PIPE_WIDTH);
            let shown = widths.iter().filter(|w| **w > 0).count();
            let gaps = 2 * shown.saturating_sub(1);
            let others: usize = widths
                .iter()
                .enumerate()
                .filter(|(c, _)| *c != flex)
                .map(|(_, w)| *w)
                .sum();
            // What is left, however little: the line keeps to the width.
            let room = width.saturating_sub(indent + gaps + others);
            if let Some(w) = widths.get_mut(flex) {
                *w = (*w).min(room);
            }
        }
        self.rows
            .iter()
            .map(|row| {
                let mut line = " ".repeat(indent);
                let mut first = true;
                for (c, width) in widths.iter().enumerate() {
                    if *width == 0 {
                        continue;
                    }
                    if !first {
                        line.push_str("  ");
                    }
                    first = false;
                    let cell = row.get(c).cloned().unwrap_or_default();
                    let text = if self.cap.is_some_and(|(column, _)| column == c) {
                        cut_middle(&cell.text, *width)
                    } else {
                        cut(&cell.text, *width)
                    };
                    let pad = " ".repeat(width.saturating_sub(cells(&text)));
                    let shown = cell
                        .tone
                        .map_or_else(|| text.clone(), |t| look.paint(t, &text));
                    if cell.right {
                        let _ = write!(line, "{pad}{shown}");
                    } else {
                        let _ = write!(line, "{shown}{pad}");
                    }
                }
                line.trim_end().to_owned()
            })
            .collect()
    }
}

/// How a task is named to a person: `#45`, `PR #12`, else its id.
#[must_use]
pub fn reference(meta: &TaskMeta) -> String {
    match (meta.role, meta.issue, meta.pr) {
        (Role::Cook, Some(n), _) => format!("#{n}"),
        (Role::Cook, None, Some(n)) if meta.extra.contains_key(crate::adopt::ADOPTED) => {
            format!("PR #{n}")
        }
        (Role::Expediter, _, Some(n)) => format!("PR #{n}"),
        _ => meta.id.to_string(),
    }
}

/// A task as a person reads it: `#45 retry failed webhooks`, or its title
/// alone when it has no number.
#[must_use]
pub fn named(meta: &TaskMeta) -> String {
    let reference = reference(meta);
    let title = title(meta);
    if reference == meta.id.as_str() {
        title
    } else {
        format!("{reference} {title}")
    }
}

/// A task by its id, then what a person reads: `shop-i39 (#39 dark mode)`.
#[must_use]
pub fn id_named(meta: &TaskMeta) -> String {
    format!("{} ({})", meta.id, named(meta))
}

/// The longest title of a task, in characters.
pub const TITLE_CHARS: usize = 80;

/// The title of a task named by free text: the first line of `text` that
/// says something, redacted, in at most [`TITLE_CHARS`] characters. An
/// ellipsis ends it when anything was left out; `None` when `text` is blank.
#[must_use]
pub fn short_title(text: &str) -> Option<String> {
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    let first = kitchn_core::redact(lines.next()?);
    let more = if lines.next().is_some() { "…" } else { "" };
    Some(crate::board_detail::clip(
        &format!("{first}{more}"),
        TITLE_CHARS,
    ))
}

/// A task's title in words, as [`short_title`] cuts it: a cook's branch read
/// as words, a plan's goal, research's question, what an inspection or
/// review looks at; its id when it has none.
#[must_use]
pub fn title(meta: &TaskMeta) -> String {
    let words = match meta.role {
        Role::Cook => meta.branch.as_deref().map(branch_title),
        Role::Gardener => meta.extra_str("goal"),
        Role::Commis => meta.extra_str("question"),
        Role::Inspector => meta.subject.as_ref().map(|s| format!("inspection of {s}")),
        Role::Expediter => meta.pr.map(|n| format!("review of PR #{n}")),
        Role::Drafter => meta.extra_str("title").map(|t| format!("issue draft: {t}")),
    };
    words
        .and_then(|w| short_title(&w))
        .unwrap_or_else(|| meta.id.to_string())
}

/// What the watcher's events call a task: its kind, then its number or its
/// [`title`]: `cook #45`, `plan split the onboarding epic`.
#[must_use]
pub fn event_name(meta: &TaskMeta) -> String {
    match (meta.role, meta.issue, meta.pr) {
        (Role::Cook, Some(n), _) => format!("cook #{n}"),
        (Role::Cook, None, _) => format!("cook: {}", title(meta)),
        (Role::Gardener, _, _) => format!("plan {}", title(meta)),
        (Role::Commis, _, _) => format!("research {}", title(meta)),
        (Role::Expediter, _, Some(n)) => format!("review #{n}"),
        (Role::Expediter, _, None) | (Role::Inspector | Role::Drafter, _, _) => title(meta),
    }
}

/// A branch read as words: `dana/retry-failed-webhooks` → `retry failed
/// webhooks`. Redacted first: a token without its dashes and underscores is
/// no longer recognised.
fn branch_title(branch: &str) -> String {
    kitchn_core::redact(branch)
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .replace(['-', '_'], " ")
}

/// Prints a warning on standard error: `! text` on a terminal, else
/// `kitchn: text`.
pub fn warn(text: &str) {
    let look = Look::stderr();
    if look.fancy {
        eprintln!("{} {text}", look.glyph(Glyph::Warn));
    } else {
        eprintln!("kitchn: {text}");
    }
}

/// The one line an error prints: what went wrong, and the cause at its root
/// when that adds something; the whole chain only with `verbose`.
#[must_use]
pub fn error_line(e: &anyhow::Error, verbose: bool) -> String {
    if verbose {
        format!("kitchn: {e:#}")
    } else {
        format!("kitchn: {}", short(e))
    }
}

/// An error as what went wrong and the cause at its root, when that adds
/// something; the causes between are left out.
#[must_use]
pub fn short(e: &anyhow::Error) -> String {
    let top = one_line(&e.to_string());
    let root = one_line(&e.root_cause().to_string());
    if top.contains(&root) {
        top
    } else {
        format!("{top}: {root}")
    }
}

/// `text` on one line: its lines joined with "; ".
fn one_line(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("; ")
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: &str = "2026-12-18T15:00:00Z";

    #[test]
    fn colour_needs_a_terminal_and_no_no_color() {
        let set = std::ffi::OsStr::new("1");
        let empty = std::ffi::OsStr::new("");
        assert!(fancy(true, None));
        assert!(fancy(true, Some(empty)), "an empty NO_COLOR is unset");
        assert!(!fancy(true, Some(set)));
        assert!(!fancy(false, None));
        assert!(!fancy(false, Some(set)));
    }

    #[test]
    fn plain_output_has_no_escape_or_glyph() {
        let look = Look::plain(NOW, "/Users/dana");
        assert_eq!(look.paint(Tone::Failed, "failed"), "failed");
        assert_eq!(look.glyph(Glyph::Done), "");
        assert_eq!(look.summary(Glyph::Done, "ready"), "ready");
        let fancy = Look {
            fancy: true,
            ..look
        };
        assert_eq!(fancy.paint(Tone::Failed, "failed"), "\x1b[31mfailed\x1b[0m");
        assert_eq!(
            fancy.summary(Glyph::Done, "ready"),
            "\x1b[32m✓\x1b[0m ready"
        );
    }

    #[test]
    fn ages_read_minutes_hours_and_days() {
        assert_eq!(ago("2026-12-18T14:59:30Z", NOW), "now");
        assert_eq!(ago("2026-12-18T14:56:00Z", NOW), "4m");
        assert_eq!(ago("2026-12-18T13:00:00.123Z", NOW), "2h");
        assert_eq!(ago("2026-12-16T15:00:01Z", NOW), "47h");
        assert_eq!(ago("2026-12-15T15:00:00Z", NOW), "3d");
    }

    #[test]
    fn an_unreadable_or_future_time_has_no_age() {
        assert_eq!(ago("yesterday", NOW), "");
        assert_eq!(ago("2026-12-18T15:00:01Z", NOW), "");
        assert_eq!(ago("", NOW), "");
    }

    #[test]
    fn the_home_folder_reads_as_a_tilde() {
        let home = Some(Path::new("/Users/dana"));
        assert_eq!(
            tilde(Path::new("/Users/dana/.kitchn-rex/worktrees/a"), home),
            "~/.kitchn-rex/worktrees/a"
        );
        assert_eq!(tilde(Path::new("/Users/dana"), home), "~");
        assert_eq!(
            tilde(Path::new("/Users/danalee/x"), home),
            "/Users/danalee/x"
        );
        assert_eq!(tilde(Path::new("/tmp/x"), None), "/tmp/x");
    }

    #[test]
    fn cutting_keeps_short_text_and_ends_long_text_in_an_ellipsis() {
        assert_eq!(cut("export invoices", 20), "export invoices");
        assert_eq!(cut("export invoices", 15), "export invoices");
        assert_eq!(cut("export invoices", 8), "export…");
        assert_eq!(cut("export invoices", 9), "export i…");
        // Wide characters take two cells each.
        assert_eq!(cut("漢字漢字", 5), "漢字…");
        assert_eq!(cut("漢字漢字", 4), "漢…");
        assert_eq!(cells(&cut("漢字漢字", 4)), 3);
        assert_eq!(cut("abc", 0), "");
    }

    fn table() -> Table {
        let mut t = Table::with_flex(1);
        t.row(vec![
            Cell::new("#8"),
            Cell::new("show the cart total in the header"),
            Cell::new("2m").right(),
        ]);
        t.row(vec![
            Cell::new("#120"),
            Cell::new("tax"),
            Cell::new("12h").right(),
        ]);
        t
    }

    #[test]
    fn columns_align_and_numbers_sit_right() {
        let look = Look::plain(NOW, "/h");
        assert_eq!(
            table().lines(&look, 2),
            [
                "  #8    show the cart total in the header   2m",
                "  #120  tax                                12h",
            ]
        );
    }

    #[test]
    fn a_narrow_terminal_cuts_the_flexible_column_only() {
        let look = Look {
            width: Some(34),
            ..Look::plain(NOW, "/h")
        };
        assert_eq!(
            table().lines(&look, 2),
            [
                "  #8    show the cart total…    2m",
                "  #120  tax                    12h"
            ]
        );
        // However narrow, the line keeps to the width the title is given.
        let tiny = Look {
            width: Some(20),
            ..look
        };
        let lines = table().lines(&tiny, 2);
        assert_eq!(lines[0], "  #8    show t…   2m");
        assert!(lines.iter().all(|l| cells(l) <= 20), "{lines:?}");
    }

    #[test]
    fn a_report_is_a_summary_labelled_facts_and_the_next_step() {
        let look = Look::plain(NOW, "/h");
        let facts = [
            ("repository", "acme/shop".to_owned()),
            ("tab", "open".to_owned()),
        ];
        assert_eq!(
            report(
                &look,
                Glyph::Done,
                "shop is ready",
                &facts,
                "cook something"
            ),
            "shop is ready\n\n  repository  acme/shop\n  tab         open\n\nnext: cook something\n"
        );
    }

    #[test]
    fn a_glyph_column_is_as_wide_as_the_glyph_not_its_colour() {
        let look = Look {
            fancy: true,
            width: Some(20),
            ..Look::plain(NOW, "/h")
        };
        let mut t = Table::with_flex(1);
        t.row(vec![
            look.glyph_cell(Glyph::Failed),
            Cell::new("a long title to cut"),
        ]);
        let line = t.lines(&look, 0).remove(0);
        // 20 cells: the glyph, two spaces, and 17 for the title.
        assert_eq!(line, "\x1b[31m✗\x1b[0m  a long title to…");
        assert!(
            Look::plain(NOW, "/h")
                .glyph_cell(Glyph::Failed)
                .text
                .is_empty()
        );
    }

    #[test]
    fn a_middle_cut_keeps_both_ends() {
        assert_eq!(
            cut_middle("kitchen-board-redesign-phase-2", 40),
            "kitchen-board-redesign-phase-2"
        );
        assert_eq!(
            cut_middle("kitchen-board-redesign-phase-2", 16),
            "kitchen-…phase-2"
        );
        assert_eq!(cells(&cut_middle("kitchen-board-redesign-phase-2", 16)), 16);
        assert_eq!(cut_middle("abc", 0), "");
        assert_eq!(cut_middle("abcdef", 1), "…");
    }

    #[test]
    fn a_capped_column_gives_its_room_to_the_flexible_one() {
        let look = Look {
            width: Some(40),
            ..Look::plain(NOW, "/h")
        };
        let mut t = Table::with_flex(1).capped(0, 12);
        t.row(vec![
            Cell::new("en-304-620-1-draft-answers-inspect-1"),
            Cell::new("inspection of the draft answers to the review"),
        ]);
        assert_eq!(
            t.lines(&look, 2),
            ["  en-304…ect-1  inspection of the draft…"]
        );
    }

    #[test]
    fn a_word_is_quoted_for_the_shell_only_when_needed() {
        assert_eq!(shell_word("/src/shop"), "/src/shop");
        assert_eq!(shell_word("/src/my shop"), "'/src/my shop'");
        assert_eq!(shell_word("it's"), "'it'\\''s'");
        assert_eq!(shell_word(""), "''");
    }

    #[test]
    fn an_empty_column_takes_no_room() {
        let mut t = Table::default();
        t.row(vec![Cell::new(""), Cell::new("a"), Cell::new("b")]);
        assert_eq!(t.lines(&Look::plain(NOW, "/h"), 0), ["a  b"]);
    }

    fn meta(json: serde_json::Value) -> TaskMeta {
        serde_json::from_value(json).unwrap_or_else(|e| unreachable!("{e}"))
    }

    #[test]
    fn tasks_are_named_by_reference_and_title() {
        let cook = meta(serde_json::json!({
            "id": "shop-i8", "role": "cook", "repo": "acme/shop", "root": "/r",
            "agent": "claude", "issue": 8, "branch": "dana/show-the-cart-total",
        }));
        assert_eq!(
            (reference(&cook), title(&cook)),
            ("#8".into(), "show the cart total".into())
        );
        let plan = meta(serde_json::json!({
            "id": "shop-plan-1", "role": "gardener", "repo": "acme/shop", "root": "/r",
            "agent": "codex", "goal": "split the\nonboarding epic",
        }));
        assert_eq!(
            (reference(&plan), title(&plan)),
            ("shop-plan-1".into(), "split the…".into())
        );
        let bare = meta(serde_json::json!({
            "id": "shop-c1", "role": "cook", "repo": "acme/shop", "root": "/r", "agent": "codex",
        }));
        assert_eq!(
            (reference(&bare), title(&bare)),
            ("shop-c1".into(), "shop-c1".into())
        );
    }

    #[test]
    fn a_short_title_is_the_first_line_cut_on_a_character() {
        assert_eq!(
            short_title("Export  orders as CSV\n").as_deref(),
            Some("Export orders as CSV"),
            "nothing left out, no ellipsis"
        );
        assert_eq!(
            short_title("\n \r\n Export orders\r\n\nWith a header row").as_deref(),
            Some("Export orders…")
        );
        let full = "é".repeat(TITLE_CHARS);
        assert_eq!(short_title(&full).as_deref(), Some(full.as_str()));
        let cut = format!("{}…", "é".repeat(TITLE_CHARS - 1));
        assert_eq!(short_title(&format!("{full}é")).as_deref(), Some(&*cut));
        assert_eq!(
            short_title(&format!("{full}\nmore")).as_deref(),
            Some(&*cut)
        );
        assert_eq!(short_title(""), None);
        assert_eq!(short_title(" \n\t\n"), None);
        // Redacted before the cut, so no part of a token is left.
        let token = crate::util::fake_github_token();
        let leak = format!("{} {token}", "x".repeat(TITLE_CHARS - 12));
        assert!(!short_title(&leak).unwrap_or_default().contains("ghp_"));
    }

    #[test]
    fn a_token_in_a_branch_is_redacted_before_it_becomes_words() {
        let token = crate::util::fake_github_token();
        for branch in [format!("dana/{token}"), token] {
            let cook = meta(serde_json::json!({
                "id": "shop-c1", "role": "cook", "repo": "acme/shop", "root": "/r",
                "agent": "claude", "branch": branch,
            }));
            assert_eq!(title(&cook), "[redacted]");
            assert_eq!(event_name(&cook), "cook: [redacted]");
        }
    }

    #[test]
    fn events_name_every_kind_of_task_shortly() {
        let named = |role: &str, extra: serde_json::Value| {
            let mut v = serde_json::json!({
                "id": "shop-t1", "role": role, "repo": "acme/shop", "root": "/r", "agent": "codex",
            });
            if let (Some(m), Some(e)) = (v.as_object_mut(), extra.as_object()) {
                m.extend(e.clone());
            }
            event_name(&meta(v))
        };
        let long = format!("{}\nand more", "word ".repeat(600));
        let cut = format!("{}word…", "word ".repeat(15));
        for (role, key, kind) in [
            ("gardener", "goal", "plan"),
            ("commis", "question", "research"),
        ] {
            assert_eq!(
                named(role, serde_json::json!({ key: "Split it" })),
                format!("{kind} Split it")
            );
            assert_eq!(
                named(role, serde_json::json!({ key: long })),
                format!("{kind} {cut}")
            );
            for blank in ["", " \n "] {
                assert_eq!(
                    named(role, serde_json::json!({ key: blank })),
                    format!("{kind} shop-t1")
                );
            }
        }
        assert_eq!(named("cook", serde_json::json!({"issue": 8})), "cook #8");
        assert_eq!(
            named(
                "cook",
                serde_json::json!({"branch": "dana/drop-the-header"})
            ),
            "cook: drop the header"
        );
        assert_eq!(named("cook", serde_json::json!({})), "cook: shop-t1");
        assert_eq!(
            named("expediter", serde_json::json!({"pr": 7})),
            "review #7"
        );
        assert_eq!(named("expediter", serde_json::json!({})), "shop-t1");
        assert_eq!(
            named("inspector", serde_json::json!({"subject": "shop-i8"})),
            "inspection of shop-i8"
        );
        assert_eq!(
            named("drafter", serde_json::json!({"title": "Add a till"})),
            "issue draft: Add a till"
        );
    }

    #[test]
    fn an_error_is_one_line_with_its_root_cause() {
        let e = anyhow::anyhow!("no such task").context("loading task shop-i9");
        assert_eq!(
            error_line(&e, false),
            "kitchn: loading task shop-i9: no such task"
        );
        let deep = e.context("reading the board");
        assert_eq!(
            error_line(&deep, false),
            "kitchn: reading the board: no such task"
        );
        assert_eq!(
            error_line(&deep, true),
            "kitchn: reading the board: loading task shop-i9: no such task"
        );
        let lines = anyhow::anyhow!("records:\nr-1\nr-2").context("dishwash");
        assert_eq!(
            error_line(&lines, false),
            "kitchn: dishwash: records:; r-1; r-2"
        );
        let alone = anyhow::anyhow!("the answer is empty");
        assert_eq!(error_line(&alone, false), "kitchn: the answer is empty");
    }
}
