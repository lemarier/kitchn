//! `kitchn todo`: one list per project of what the owner has to do (renew
//! a domain, approve a payment, sign in somewhere) and of the sous-chef's
//! own follow-ups (an issue to file, a check to run again). Each to-do
//! names whose it is ([`Side`]). The list is kept in the house at
//! `<home>/projects/<project>/todos.json` and shown on the board's To-do
//! tab, so it does not live in a chat, a journal or a session.
//!
//! The owner and the sous-chef add and tick them, each for itself unless
//! `--for` says otherwise; a worker's `kitchn todo add` is proposed to its
//! sous-chef, which adds it when the owner really must do it (as with
//! memory). Every text is redacted with the shared filter before it is
//! kept.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use anyhow::{Context, Result, anyhow, bail};
use kitchn_core::{Home, TaskId};
use serde::{Deserialize, Serialize};

use crate::memory::Caller;
use crate::util::{now_secs, utc_from_unix};

/// The longest to-do, in characters.
pub const TEXT_CHARS: usize = 300;

/// The most open to-dos each side has in a project: past it, adding one for
/// that side is refused, so neither fills the other's list.
pub const MAX_OPEN: usize = 100;

/// How many done to-dos a project keeps, the newest: older ones go.
pub const DONE_KEPT: usize = 50;

/// The longest a file of to-dos may be, in bytes: a bigger one is not read.
const FILE_BYTES: u64 = 1024 * 1024;

/// A to-do's number in its project.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TodoId(u32);

impl fmt::Display for TodoId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

impl FromStr for TodoId {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        s.trim_start_matches('#')
            .parse::<u32>()
            .ok()
            .filter(|n| *n > 0)
            .map(Self)
            .ok_or_else(|| anyhow!("{s:?} is not a to-do: a number from kitchn todo list"))
    }
}

/// A side of a project's to-dos: whose one is, and who added it. The
/// owner's sort first.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, clap::ValueEnum,
)]
#[serde(rename_all = "kebab-case")]
pub enum Side {
    /// The project's owner.
    Owner,
    /// The project's sous-chef.
    SousChef,
}

impl Side {
    /// The side whose to-do is not said: the owner. A file written before
    /// to-dos named a side held only the owner's.
    const fn unsaid() -> Self {
        Self::Owner
    }
}

impl fmt::Display for Side {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(match self {
            Self::Owner => "owner",
            Self::SousChef => "sous-chef",
        })
    }
}

/// One thing the owner or the sous-chef has to do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Todo {
    pub id: TodoId,
    /// Whose it is.
    #[serde(rename = "for", default = "Side::unsaid")]
    pub side: Side,
    /// What to do: one line, redacted.
    pub text: String,
    /// The task it is about.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about: Option<TaskId>,
    /// When it is due, in UTC.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due: Option<String>,
    pub added_at: String,
    pub added_by: Side,
    /// When it was ticked, in UTC.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub done_at: Option<String>,
}

impl Todo {
    /// Whether it still waits.
    #[must_use]
    pub const fn open(&self) -> bool {
        self.done_at.is_none()
    }
}

/// A project's file of to-dos.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Book {
    /// The number the next to-do gets: never one a pruned to-do had.
    next: u32,
    todos: Vec<Todo>,
}

/// `text` as a to-do keeps it: its whitespace runs made single spaces,
/// redacted, at most [`TEXT_CHARS`] characters.
///
/// # Errors
/// When it is empty or too long.
pub fn clean_text(text: &str) -> Result<String> {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.is_empty() {
        bail!("a to-do says what to do: its text is empty");
    }
    let line = kitchn_core::redact(&line).into_owned();
    if line.chars().count() > TEXT_CHARS {
        bail!("a to-do has at most {TEXT_CHARS} characters: say it shorter");
    }
    Ok(line)
}

/// The time `due` names, in seconds since 1970, at `now`: a span from now
/// (`45m`, `2h`, `3d`, `in 2h`) or a UTC time (`2026-12-22T09:00Z`,
/// `2026-12-22T09:00:00Z`).
///
/// # Errors
/// When it is neither.
pub fn parse_due(due: &str, now: u64) -> Result<u64> {
    let raw = due.trim();
    let span = raw.strip_prefix("in ").unwrap_or(raw).trim();
    let unit = |suffix: char, secs: u64| {
        span.strip_suffix(suffix)
            .and_then(|n| n.parse::<u64>().ok())
            .and_then(|n| n.checked_mul(secs))
    };
    if let Some(secs) = unit('m', 60)
        .or_else(|| unit('h', 3_600))
        .or_else(|| unit('d', 86_400))
    {
        return now
            .checked_add(secs)
            .ok_or_else(|| anyhow!("--due {raw:?} is too far"));
    }
    // A time without seconds gets them.
    let full = match raw.strip_suffix('Z') {
        Some(body) if body.matches(':').count() == 1 => format!("{body}:00Z"),
        Some(_) | None => raw.to_owned(),
    };
    crate::util::unix_from_utc(&full).ok_or_else(|| {
        anyhow!("--due {raw:?} is not a time: a span (45m, 2h, 3d) or UTC (2026-12-22T09:00Z)")
    })
}

/// `due in 3h`, `overdue 2d`, `due now`: a due time from `now`.
#[must_use]
pub fn due_text(due: &str, now: u64) -> String {
    let Some(at) = crate::util::unix_from_utc(due) else {
        return format!("due {due}");
    };
    match at.cmp(&now) {
        std::cmp::Ordering::Greater => format!("due in {}", crate::jobs::span(at - now)),
        std::cmp::Ordering::Equal => "due now".to_owned(),
        std::cmp::Ordering::Less => format!("overdue {}", crate::jobs::span(now - at)),
    }
}

/// A project's to-dos, at `<home>/projects/<project>/todos.json`.
struct Store {
    path: PathBuf,
}

impl Store {
    fn open(home: &Home, project: &str) -> Result<Self> {
        if !kitchn_core::valid_project(project) {
            bail!("{project:?} is not a project name");
        }
        Ok(Self {
            path: home
                .root()
                .join("projects")
                .join(project)
                .join("todos.json"),
        })
    }

    /// Its to-dos; none when the file does not exist.
    fn read(&self) -> Result<Book> {
        read_book(&self.path)
    }

    /// Writes `book` all at once, its oldest done to-dos past
    /// [`DONE_KEPT`] left out.
    fn write(&self, mut book: Book) -> Result<()> {
        let mut done: Vec<(String, TodoId)> = book
            .todos
            .iter()
            .filter_map(|t| Some((t.done_at.clone()?, t.id)))
            .collect();
        if done.len() > DONE_KEPT {
            done.sort_unstable_by(|a, b| b.cmp(a));
            let gone: Vec<TodoId> = done.into_iter().skip(DONE_KEPT).map(|(_, id)| id).collect();
            book.todos.retain(|t| !gone.contains(&t.id));
        }
        let dir = self
            .path
            .parent()
            .context("a to-do file has a folder")?
            .to_path_buf();
        kitchn_core::private::create_dir_all(&dir)
            .with_context(|| format!("creating {}", dir.display()))?;
        let tmp = dir.join(format!(".todos.{}.tmp", uuid::Uuid::new_v4()));
        kitchn_core::private::write(&tmp, serde_json::to_string_pretty(&book)?)
            .with_context(|| format!("writing {}", tmp.display()))?;
        fs::rename(&tmp, &self.path).with_context(|| format!("writing {}", self.path.display()))
    }
}

/// The to-dos in `path`; none when it does not exist.
fn read_book(path: &Path) -> Result<Book> {
    let file = match fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Book::default()),
        Err(e) => return Err(anyhow!("reading {}: {e}", path.display())),
    };
    let len = file
        .metadata()
        .with_context(|| format!("reading {}", path.display()))?
        .len();
    if len > FILE_BYTES {
        bail!(
            "{} is {len} bytes, over {FILE_BYTES}: not read",
            path.display()
        );
    }
    serde_json::from_reader(std::io::BufReader::new(file))
        .with_context(|| format!("reading {}", path.display()))
}

/// What a new to-do says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewTodo {
    /// Whose it is.
    pub side: Side,
    /// Its text, cleaned ([`clean_text`]).
    pub text: String,
    pub about: Option<TaskId>,
    /// When it is due, in seconds since 1970.
    pub due: Option<u64>,
}

impl NewTodo {
    /// A to-do from the command line at `now`: its text cleaned, the task
    /// it is about one kitchn knows, its due time read.
    ///
    /// # Errors
    /// When the text, the task or the time is refused.
    pub fn new(
        home: &Home,
        side: Side,
        text: &str,
        about: Option<&str>,
        due: Option<&str>,
        now: u64,
    ) -> Result<Self> {
        let about = about
            .map(|a| -> Result<TaskId> {
                let id = TaskId::new(a)?;
                home.load(&id)
                    .map_err(|_| anyhow!("--about {a:?}: no task kitchn knows"))?;
                Ok(id)
            })
            .transpose()?;
        Ok(Self {
            side,
            text: clean_text(text)?,
            about,
            due: due.map(|d| parse_due(d, now)).transpose()?,
        })
    }
}

/// Refuses one more open to-do for `side` past [`MAX_OPEN`].
fn room_for(book: &Book, project: &str, side: Side) -> Result<()> {
    let open = book.todos.iter().filter(|t| t.open() && t.side == side);
    if open.count() >= MAX_OPEN {
        bail!(
            "{project} has {MAX_OPEN} open to-dos for the {side}: tick some first (kitchn todo done <n>)"
        );
    }
    Ok(())
}

/// Adds `new` to `project`'s to-dos for `by` at `now`, under the house
/// lock.
///
/// # Errors
/// When its side has [`MAX_OPEN`] waiting already, or the file cannot be read or written.
fn add_in(home: &Home, project: &str, by: Side, new: NewTodo, now: u64) -> Result<Todo> {
    let store = Store::open(home, project)?;
    let _lock = home.lock()?;
    let mut book = store.read()?;
    room_for(&book, project, new.side)?;
    let highest = book.todos.iter().map(|t| t.id.0).max().unwrap_or(0);
    let n = book.next.max(highest.saturating_add(1)).max(1);
    let todo = Todo {
        id: TodoId(n),
        side: new.side,
        text: new.text,
        about: new.about,
        due: new.due.map(utc_from_unix),
        added_at: utc_from_unix(now),
        added_by: by,
        done_at: None,
    };
    book.next = n.checked_add(1).context("no to-do number left")?;
    book.todos.push(todo.clone());
    store.write(book)?;
    Ok(todo)
}

/// Ticks to-do `id` of `project` at `now`, under the house lock.
///
/// # Errors
/// When it does not exist, is done already, or the file cannot be written.
fn done_in(home: &Home, project: &str, id: TodoId, now: u64) -> Result<Todo> {
    let store = Store::open(home, project)?;
    let _lock = home.lock()?;
    let mut book = store.read()?;
    let todo = book
        .todos
        .iter_mut()
        .find(|t| t.id == id)
        .ok_or_else(|| anyhow!("{project} has no to-do {id} (kitchn todo list shows them)"))?;
    if let Some(at) = &todo.done_at {
        bail!("to-do {id} was done at {at}");
    }
    todo.done_at = Some(utc_from_unix(now));
    let done = todo.clone();
    store.write(book)?;
    Ok(done)
}

/// A to-do with its project, as the board and `kitchn todo list` show it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TodoRow {
    pub project: String,
    #[serde(flatten)]
    pub todo: Todo,
}

/// The projects with a to-do file.
fn projects(home: &Home) -> Result<Vec<String>> {
    let dir = home.root().join("projects");
    let entries = match fs::read_dir(&dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(anyhow!("listing {}: {e}", dir.display())),
    };
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry.with_context(|| format!("listing {}", dir.display()))?;
        if let Some(name) = entry.file_name().to_str()
            && kitchn_core::valid_project(name)
            && entry.path().join("todos.json").is_file()
        {
            names.push(name.to_owned());
        }
    }
    names.sort();
    Ok(names)
}

/// The to-dos of `project` (`None`: every project): open ones first, the
/// owner's before the sous-chef's, each side's soonest due first and those
/// without a due time after them; then done ones, the newest first; and
/// what could not be read.
#[must_use]
pub fn rows(home: &Home, project: Option<&str>) -> (Vec<TodoRow>, Vec<String>) {
    let names = match project {
        Some(p) => vec![p.to_owned()],
        None => match projects(home) {
            Ok(names) => names,
            Err(e) => return (Vec::new(), vec![format!("{e:#}")]),
        },
    };
    let mut rows = Vec::new();
    let mut errors = Vec::new();
    for name in names {
        match Store::open(home, &name).and_then(|s| s.read()) {
            Ok(book) => rows.extend(book.todos.into_iter().map(|todo| TodoRow {
                project: name.clone(),
                todo,
            })),
            Err(e) => errors.push(format!("{name}'s to-dos: {e:#}")),
        }
    }
    sort(&mut rows);
    (rows, errors)
}

/// Open first (the owner's, then the sous-chef's; soonest due, then
/// undated, by number), then done (newest first, whoever's they are and
/// whatever their due time).
fn sort(rows: &mut [TodoRow]) {
    rows.sort_by(|a, b| {
        let key = |r: &TodoRow| {
            let due = r.todo.due.as_deref().filter(|_| r.todo.open());
            (
                !r.todo.open(),
                r.todo.open().then_some(r.todo.side),
                due.is_none(),
                due.map(str::to_owned),
                std::cmp::Reverse(r.todo.done_at.clone()),
                r.project.clone(),
                r.todo.id,
            )
        };
        key(a).cmp(&key(b))
    });
}

/// The line a worker's to-do is proposed to its sous-chef with.
fn proposal_line(task: &TaskId, new: &NewTodo) -> String {
    use std::fmt::Write as _;
    let mut add = format!(
        "kitchn todo add {} --for {}",
        crate::human::shell_word(&new.text),
        new.side
    );
    if let Some(about) = &new.about {
        let _ = write!(add, " --about {about}");
    }
    if let Some(due) = new.due {
        let _ = write!(add, " --due {}", utc_from_unix(due));
    }
    let when = match new.side {
        Side::Owner => "If only the owner can do it, add it",
        Side::SousChef => "If it is worth keeping, add it",
    };
    format!(
        "kitchn todo: {task} proposes a to-do for the {}: {}. {when}: {add}",
        new.side, new.text
    )
}

/// The project a folder belongs to, for the owner (see
/// [`crate::memory::project`]).
fn project_for(home: &Home, caller: &Caller, dir: &Path) -> Result<String> {
    crate::memory::project(home, caller, dir)
}

/// Whose a to-do `caller` adds is when `--for` does not say: its own; a
/// worker proposes what the owner has to do.
const fn own_side(caller: &Caller) -> Side {
    match caller {
        Caller::Owner | Caller::Worker(_) => Side::Owner,
        Caller::SousChef { .. } => Side::SousChef,
    }
}

/// `kitchn todo add`: for `side`, or the caller's own ([`own_side`]).
///
/// # Errors
/// When the to-do is refused or cannot be kept or proposed.
pub fn run_add(
    text: &str,
    side: Option<Side>,
    about: Option<&str>,
    due: Option<&str>,
    dir: &Path,
) -> Result<()> {
    let home = Home::from_env()?;
    let caller = Caller::of(&home, std::env::var("KR_TASK").ok().as_deref())?;
    let project = project_for(&home, &caller, dir)?;
    let new = NewTodo::new(
        &home,
        side.unwrap_or_else(|| own_side(&caller)),
        text,
        about,
        due,
        now_secs(),
    )?;
    let by = match &caller {
        Caller::Owner => Side::Owner,
        Caller::SousChef { .. } => Side::SousChef,
        Caller::Worker(meta) => {
            let sous = crate::sous::Sous::new(&home, &project);
            let told = crate::outbox::tell_sous(
                &home,
                &kitchn_core::RexCli::from_env(),
                &sous,
                &crate::outbox::Key::Line(uuid::Uuid::new_v4().to_string()),
                &crate::outbox::Sender::Task(meta.id.clone()),
                &proposal_line(&meta.id, &new),
            )?;
            println!(
                "proposed to {project}'s sous-chef{}: it decides whether to add the to-do. Carry on.",
                if told.reached() {
                    ""
                } else {
                    " (it gets it once it can take it)"
                }
            );
            return Ok(());
        }
    };
    let todo = add_in(&home, &project, by, new, now_secs())?;
    let due = todo
        .due
        .as_deref()
        .map(|d| format!(" ({})", due_text(d, now_secs())))
        .unwrap_or_default();
    let whose = match todo.side {
        Side::Owner => project,
        Side::SousChef => format!("{project}'s sous-chef"),
    };
    println!("to-do {} for {whose}: {}{due}", todo.id, todo.text);
    Ok(())
}

/// `kitchn todo done <n>`.
///
/// # Errors
/// When a worker asks, or the to-do cannot be ticked.
pub fn run_done(id: TodoId, dir: &Path) -> Result<()> {
    let home = Home::from_env()?;
    let caller = Caller::of(&home, std::env::var("KR_TASK").ok().as_deref())?;
    if let Caller::Worker(meta) = &caller {
        bail!(
            "{} cannot tick to-dos: the owner or the sous-chef does",
            meta.id
        );
    }
    let project = project_for(&home, &caller, dir)?;
    let todo = done_in(&home, &project, id, now_secs())?;
    println!("done: to-do {} of {project}: {}", todo.id, todo.text);
    Ok(())
}

/// `kitchn todo list [--all] [--json]`.
///
/// # Errors
/// When a file of to-dos cannot be read.
pub fn run_list(all: bool, json: bool, dir: &Path) -> Result<()> {
    let home = Home::from_env()?;
    let caller = Caller::of(&home, std::env::var("KR_TASK").ok().as_deref())?;
    let project = project_for(&home, &caller, dir)?;
    print!("{}", listing(&home, &project, all, json, now_secs())?);
    Ok(())
}

/// What `kitchn todo list` prints for `project` at `now`.
fn listing(home: &Home, project: &str, all: bool, json: bool, now: u64) -> Result<String> {
    use std::fmt::Write as _;
    let (rows, errors) = rows(home, Some(project));
    if let Some(e) = errors.first() {
        bail!("{e}");
    }
    let shown: Vec<&TodoRow> = rows.iter().filter(|r| all || r.todo.open()).collect();
    if json {
        return Ok(format!("{}\n", serde_json::to_string_pretty(&shown)?));
    }
    let mut out = String::new();
    let done = rows.iter().filter(|r| !r.todo.open()).count();
    if shown.is_empty() {
        let _ = writeln!(out, "no to-dos for {project}");
    }
    for r in shown {
        let t = &r.todo;
        let mut tail = Vec::new();
        if let Some(due) = &t.due {
            tail.push(due_text(due, now));
        }
        if let Some(about) = &t.about {
            tail.push(format!("about {about}"));
        }
        if let Some(at) = &t.done_at {
            tail.push(format!("done {at}"));
        }
        let tail = if tail.is_empty() {
            String::new()
        } else {
            format!("  ({})", tail.join(", "))
        };
        let mark = if t.open() { ' ' } else { 'x' };
        let _ = writeln!(out, "{mark}{:>3}  {:<9}  {}{tail}", t.id, t.side, t.text);
    }
    if !all && done > 0 {
        let _ = writeln!(out, "     ({done} done: kitchn todo list --all)");
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000;

    fn home() -> (tempfile::TempDir, Home) {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("kr"));
        (tmp, home)
    }

    fn new(text: &str, due: Option<u64>) -> NewTodo {
        NewTodo {
            side: Side::Owner,
            text: clean_text(text).unwrap_or_else(|e| unreachable!("{e:#}")),
            about: None,
            due,
        }
    }

    fn add(home: &Home, text: &str, due: Option<u64>) -> Todo {
        add_in(home, "acme", Side::Owner, new(text, due), NOW)
            .unwrap_or_else(|e| unreachable!("{e:#}"))
    }

    #[test]
    fn a_to_do_is_one_redacted_line_of_bounded_length() {
        assert_eq!(
            clean_text("  renew the\n acme.dev   domain ")
                .ok()
                .as_deref(),
            Some("renew the acme.dev domain")
        );
        let token = crate::util::fake_github_token();
        let secret =
            clean_text(&format!("log in with {token}")).unwrap_or_else(|e| unreachable!("{e:#}"));
        assert!(!secret.contains(&token), "{secret}");
        assert!(secret.contains(kitchn_core::REDACTED), "{secret}");
        assert!(clean_text(&"a".repeat(TEXT_CHARS)).is_ok());
        assert!(clean_text(&"a".repeat(TEXT_CHARS + 1)).is_err());
        assert!(clean_text(" \n ").is_err());
    }

    #[test]
    fn a_due_time_is_a_span_or_a_utc_time() {
        assert_eq!(parse_due("45m", NOW).ok(), Some(NOW + 45 * 60));
        assert_eq!(parse_due("in 2h", NOW).ok(), Some(NOW + 7_200));
        assert_eq!(parse_due("3d", NOW).ok(), Some(NOW + 3 * 86_400));
        assert_eq!(
            parse_due("2026-12-22T09:00Z", NOW).ok(),
            crate::util::unix_from_utc("2026-12-22T09:00:00Z")
        );
        assert_eq!(
            parse_due("2026-12-22T09:00:30Z", NOW).ok(),
            crate::util::unix_from_utc("2026-12-22T09:00:30Z")
        );
        for bad in [
            "tomorrow",
            "2h30",
            "-2h",
            "2026-12-22",
            "",
            "18446744073709551615d",
        ] {
            assert!(parse_due(bad, NOW).is_err(), "{bad:?} was taken");
        }
    }

    #[test]
    fn a_due_time_reads_from_now() {
        let at = |secs: u64| utc_from_unix(secs);
        assert_eq!(due_text(&at(NOW + 3 * 3_600), NOW), "due in 3h");
        assert_eq!(due_text(&at(NOW), NOW), "due now");
        assert_eq!(due_text(&at(NOW - 3 * 86_400), NOW), "overdue 3d");
        assert_eq!(due_text("whenever", NOW), "due whenever");
    }

    #[test]
    fn to_dos_are_numbered_kept_per_project_and_ticked_once() {
        let (_tmp, home) = home();
        let first = add(&home, "renew the domain", Some(NOW + 60));
        let second = add(&home, "approve the invoice", None);
        assert_eq!((first.id, second.id), (TodoId(1), TodoId(2)));
        assert_eq!(first.added_by, Side::Owner);
        let other = add_in(&home, "shop", Side::SousChef, new("sign in", None), NOW)
            .unwrap_or_else(|e| unreachable!("{e:#}"));
        assert_eq!(other.id, TodoId(1), "numbers are per project");
        let done =
            done_in(&home, "acme", TodoId(1), NOW + 5).unwrap_or_else(|e| unreachable!("{e:#}"));
        assert_eq!(done.done_at, Some(utc_from_unix(NOW + 5)));
        assert!(
            done_in(&home, "acme", TodoId(1), NOW + 6)
                .err()
                .is_some_and(|e| e.to_string().contains("was done at"))
        );
        assert!(done_in(&home, "acme", TodoId(9), NOW).is_err());
        let file = home.root().join("projects/acme/todos.json");
        assert!(file.is_file());
        let (rows, errors) = rows(&home, None);
        assert!(errors.is_empty(), "{errors:?}");
        let seen: Vec<(&str, u32, bool)> = rows
            .iter()
            .map(|r| (r.project.as_str(), r.todo.id.0, r.todo.open()))
            .collect();
        assert_eq!(
            seen,
            [("acme", 2, true), ("shop", 1, true), ("acme", 1, false)]
        );
    }

    /// A to-do `text` for the sous-chef, added by itself.
    fn add_sous(home: &Home, text: &str, due: Option<u64>) -> Result<Todo> {
        let new = NewTodo {
            side: Side::SousChef,
            ..new(text, due)
        };
        add_in(home, "acme", Side::SousChef, new, NOW)
    }

    #[test]
    fn the_owner_s_come_before_the_sous_chef_s_whatever_is_due() {
        let (_tmp, home) = home();
        add_sous(&home, "file the issue", Some(NOW + 60)).unwrap_or_else(|e| unreachable!("{e:#}"));
        add(&home, "sign in", None);
        add(&home, "approve the invoice", Some(NOW + 7_200));
        add_sous(&home, "rerun the check", None).unwrap_or_else(|e| unreachable!("{e:#}"));
        assert_eq!(
            listing(&home, "acme", false, false, NOW).unwrap_or_default(),
            "   3  owner      approve the invoice  (due in 2h)\n   2  owner      sign in\n   1  sous-chef  file the issue  (due in 1m)\n   4  sous-chef  rerun the check\n"
        );
        // Done ones come newest first, whoever's they are.
        done_in(&home, "acme", TodoId(2), NOW + 1).unwrap_or_else(|e| unreachable!("{e:#}"));
        done_in(&home, "acme", TodoId(1), NOW + 2).unwrap_or_else(|e| unreachable!("{e:#}"));
        let (rows, _) = rows(&home, Some("acme"));
        let ids: Vec<u32> = rows.iter().map(|r| r.todo.id.0).collect();
        assert_eq!(ids, [3, 4, 1, 2]);
    }

    #[test]
    fn a_full_list_on_one_side_leaves_the_other_room() {
        let (_tmp, home) = home();
        for n in 0..MAX_OPEN {
            add_sous(&home, &format!("follow-up {n}"), None)
                .unwrap_or_else(|e| unreachable!("{e:#}"));
        }
        assert!(
            add_sous(&home, "one more", None)
                .err()
                .is_some_and(|e| e.to_string().contains("open to-dos for the sous-chef"))
        );
        assert_eq!(add(&home, "sign in", None).side, Side::Owner);
    }

    #[test]
    fn a_to_do_kept_before_sides_is_the_owner_s_and_says_so_once_written() {
        let (_tmp, home) = home();
        let dir = home.root().join("projects/acme");
        kitchn_core::private::create_dir_all(&dir).unwrap_or_else(|e| unreachable!("{e}"));
        let file = dir.join("todos.json");
        fs::write(
            &file,
            r#"{"next": 2, "todos": [{"id": 1, "text": "sign in",
                "addedAt": "2026-12-21T10:00:00Z", "addedBy": "sous-chef"}]}"#,
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        add_sous(&home, "file the issue", None).unwrap_or_else(|e| unreachable!("{e:#}"));
        let kept: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&file).unwrap_or_default())
                .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(kept["todos"][0]["for"], "owner");
        assert_eq!(kept["todos"][1]["for"], "sous-chef");
        // A side kitchn does not know is refused, not taken for the owner.
        fs::write(
            &file,
            r#"{"next": 2, "todos": [{"id": 1, "for": "cook", "text": "x",
                "addedAt": "2026-12-21T10:00:00Z", "addedBy": "owner"}]}"#,
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(listing(&home, "acme", false, false, NOW).is_err());
    }

    #[test]
    fn a_to_do_is_its_adder_s_own_unless_said() {
        assert_eq!(own_side(&Caller::Owner), Side::Owner);
        let sous = Caller::SousChef {
            project: "acme".into(),
        };
        assert_eq!(own_side(&sous), Side::SousChef);
    }

    #[test]
    fn done_to_dos_come_newest_first_whatever_their_due_time() {
        let (_tmp, home) = home();
        add(&home, "due late, done last", Some(NOW + 7_200));
        add(&home, "due soon, done first", Some(NOW + 60));
        done_in(&home, "acme", TodoId(2), NOW + 1).unwrap_or_else(|e| unreachable!("{e:#}"));
        done_in(&home, "acme", TodoId(1), NOW + 2).unwrap_or_else(|e| unreachable!("{e:#}"));
        let (rows, _) = rows(&home, Some("acme"));
        let ids: Vec<u32> = rows.iter().map(|r| r.todo.id.0).collect();
        assert_eq!(ids, [1, 2]);
    }

    #[test]
    fn open_to_dos_come_soonest_due_first() {
        let (_tmp, home) = home();
        add(&home, "no due time", None);
        add(&home, "later", Some(NOW + 7_200));
        add(&home, "soon", Some(NOW + 60));
        let (rows, _) = rows(&home, Some("acme"));
        let texts: Vec<&str> = rows.iter().map(|r| r.todo.text.as_str()).collect();
        assert_eq!(texts, ["soon", "later", "no due time"]);
    }

    #[test]
    fn open_to_dos_are_capped_and_old_done_ones_pruned() {
        let (_tmp, home) = home();
        for n in 0..MAX_OPEN {
            add(&home, &format!("task {n}"), None);
        }
        assert!(
            add_in(&home, "acme", Side::Owner, new("one more", None), NOW)
                .err()
                .is_some_and(|e| e.to_string().contains("open to-dos"))
        );
        for n in 1..=u32::try_from(DONE_KEPT + 5).unwrap_or(0) {
            done_in(&home, "acme", TodoId(n), NOW + u64::from(n))
                .unwrap_or_else(|e| unreachable!("{e:#}"));
        }
        let (rows, _) = rows(&home, Some("acme"));
        let done: Vec<u32> = rows
            .iter()
            .filter(|r| !r.todo.open())
            .map(|r| r.todo.id.0)
            .collect();
        assert_eq!(done.len(), DONE_KEPT);
        assert_eq!(done.first(), Some(&55), "the newest kept");
        assert_eq!(done.last(), Some(&6), "the oldest five went");
        // A pruned number is never given again.
        let next = add(&home, "after", None);
        assert_eq!(next.id, TodoId(101));
    }

    #[test]
    fn a_broken_file_is_said_not_taken_for_none() {
        let (_tmp, home) = home();
        let dir = home.root().join("projects/acme");
        kitchn_core::private::create_dir_all(&dir).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(dir.join("todos.json"), "{not json").unwrap_or_else(|e| unreachable!("{e}"));
        let (rows, errors) = rows(&home, Some("acme"));
        assert!(rows.is_empty());
        assert!(
            errors
                .first()
                .is_some_and(|e| e.starts_with("acme's to-dos")),
            "{errors:?}"
        );
        assert!(listing(&home, "acme", false, false, NOW).is_err());
        assert!(add_in(&home, "acme", Side::Owner, new("x", None), NOW).is_err());
        assert!(Store::open(&home, "../etc").is_err());
    }

    #[test]
    fn the_list_folds_done_ones_away_unless_all() {
        let (_tmp, home) = home();
        add(&home, "renew the domain", Some(NOW + 3 * 3_600));
        add(&home, "approve the invoice", None);
        done_in(&home, "acme", TodoId(2), NOW).unwrap_or_else(|e| unreachable!("{e:#}"));
        let text = listing(&home, "acme", false, false, NOW).unwrap_or_default();
        assert_eq!(
            text,
            "   1  owner      renew the domain  (due in 3h)\n     (1 done: kitchn todo list --all)\n"
        );
        let all = listing(&home, "acme", true, false, NOW).unwrap_or_default();
        assert!(
            all.contains("x  2  owner      approve the invoice  (done "),
            "{all}"
        );
        let json = listing(&home, "acme", false, true, NOW).unwrap_or_default();
        let parsed: serde_json::Value =
            serde_json::from_str(&json).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(parsed[0]["project"], "acme");
        assert_eq!(parsed[0]["text"], "renew the domain");
        assert_eq!(parsed[0]["addedBy"], "owner");
        assert_eq!(parsed[0]["for"], "owner");
        assert_eq!(parsed.as_array().map(Vec::len), Some(1));
        let (_t, empty) = super::tests::home();
        assert_eq!(
            listing(&empty, "acme", false, false, NOW).unwrap_or_default(),
            "no to-dos for acme\n"
        );
    }

    #[test]
    fn a_worker_s_proposal_carries_the_command_to_add_it() {
        let mut todo = new("renew acme's $(domain)", Some(NOW));
        todo.about = TaskId::new("acme-i37").ok();
        let task = TaskId::new("acme-i40").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            proposal_line(&task, &todo),
            format!(
                "kitchn todo: acme-i40 proposes a to-do for the owner: renew acme's $(domain). If only the owner can do it, add it: kitchn todo add 'renew acme'\\''s $(domain)' --for owner --about acme-i37 --due {}",
                utc_from_unix(NOW)
            )
        );
    }

    #[test]
    fn about_names_a_task_kitchn_knows() {
        let (_tmp, home) = home();
        assert!(
            NewTodo::new(&home, Side::Owner, "x", Some("acme-i99"), None, NOW)
                .err()
                .is_some_and(|e| e.to_string().contains("no task kitchn knows"))
        );
        assert!(
            NewTodo::new(
                &home,
                Side::Owner,
                "x",
                Some("no spaces allowed"),
                None,
                NOW
            )
            .is_err()
        );
        let ok = NewTodo::new(&home, Side::Owner, "x", None, Some("2h"), NOW)
            .unwrap_or_else(|e| unreachable!("{e:#}"));
        assert_eq!(ok.due, Some(NOW + 7_200));
    }

    #[test]
    fn to_do_numbers_read_with_or_without_a_hash() {
        assert_eq!("3".parse::<TodoId>().ok(), Some(TodoId(3)));
        assert_eq!("#3".parse::<TodoId>().ok(), Some(TodoId(3)));
        assert!("0".parse::<TodoId>().is_err());
        assert!("three".parse::<TodoId>().is_err());
    }
}
