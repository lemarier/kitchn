//! `kitchn souschef`: each repository's sous-chef, an agent (its station's:
//! Claude unless set) that coordinates kitchn's work there and is always
//! present: started with the first cook, reopened when activity arrives, with
//! the project's board under its pane. A reopened sous-chef resumes its
//! session: Claude's by the id kitchn gave it, Codex's by the id kitchn found
//! (see [`crate::codex_session`]); without one it starts fresh from its brief
//! and journal.
//!
//! It is not a task: its record lives in `<home>/sous/<name>/`. Keep-alive
//! (`kitchn souschef ensure --all`, [`crate::keepalive`]) reopens it when its
//! pane closes, within the start cap.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use kitchn_core::{
    Agent, BlockId, Briefs, Card, Home, Launch, Pane, Place, Placed, Reader, RexCli, SousBrief,
    SplitDirection, TaskId, install_standards, role_card, standards_for,
};
use serde::{Deserialize, Serialize};

use crate::board_keep::{self, Relaunches, Running};
use crate::changes::Moment;
use crate::keepalive::{self, Cause, SousLock, Trigger, agent_open, present};
use crate::launch::{Interactive, board_tab_env, kitchn_exe, repo_place, tab_command};
use crate::repo::run;
use crate::util::{now_utc, say};

/// At most this many starts in [`START_WINDOW`] seconds: a sous-chef that
/// keeps dying must not be restarted in a loop.
pub(crate) const MAX_STARTS: usize = 3;
pub(crate) const START_WINDOW: u64 = 600;

/// Seconds since 1970 (0 if the clock is before it).
pub(crate) fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// What [`ensure_by`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ensured {
    /// It is off: nothing opened.
    Off,
    /// It and its board were open: nothing opened.
    Open,
    /// It was open; its board was re-added.
    BoardAdded,
    /// It was open; its board, running a replaced binary, was opened again.
    BoardRestarted,
    /// Another kitchn holds it; keep-alive left it to that one.
    Busy,
    /// A start that did not finish left no pane yet: keep-alive waits for
    /// it ([`START_GRACE_SECS`]) rather than open a second one.
    Waiting,
    /// It started too often: not reopened, the owner was asked.
    Capped,
    /// Reopened on its own session.
    Resumed,
    /// Started for the first time (or on another agent or checkout).
    Fresh,
    /// Started fresh because its earlier session could not be resumed.
    FreshNoSession,
}

/// A sous-chef's record.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SousMeta {
    /// The project's name (its checkout's folder).
    pub name: String,
    /// The main checkout.
    pub root: PathBuf,
    /// `owner/name`.
    pub repo: String,
    /// Its Claude session id, kept so a reopened Claude sous-chef resumes.
    pub uuid: String,
    /// The agent it runs on; none: Claude (records from before Codex).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<Agent>,
    /// A Codex sous-chef's session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex: Option<CodexSous>,
    /// Its tab.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<String>,
    /// Its pane.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block: Option<BlockId>,
    /// The board pane under it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub board_block: Option<BlockId>,
    /// The nonce its board was launched with, which the board reports.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub board_nonce: Option<String>,
    /// The GitHub account it runs as, which every way back into it takes
    /// from here; none: not on GitHub, or not started since accounts are.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github_account: Option<String>,
    /// When it last started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    /// A start in progress since then: written before Rex opens the pane,
    /// cleared once the start is done. A later run that finds it with a
    /// live pane adopts that pane instead of opening another.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub starting: Option<String>,
    /// The Rex server that start opens its pane on, written with it: the
    /// pane is looked for there, whichever server a later run speaks to.
    /// Text as saved, checked when used: a record that does not read would
    /// pass for a sous-chef never started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub starting_on: Option<String>,
    /// When it last started fresh because its session could not be
    /// resumed; cleared when it next resumes. The board shows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fresh_start: Option<String>,
    /// Where its code host was found: the host its origin names (an SSH
    /// alias, say), the host that is, or why it has none. None for a
    /// workspace, and until the project's code host is first found (the
    /// owner's house holds records without it: each is found and saved
    /// once, on its next start).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detected: Option<crate::remote_host::Detected>,
    /// Fields this version does not know, kept as they are.
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

impl SousMeta {
    /// Whether its code host is to be found and saved: none recorded yet,
    /// or git only (an SSH alias added to ssh's config, or glab set up
    /// since, may give it one).
    #[must_use]
    pub fn host_stale(&self) -> bool {
        !self.repo.starts_with(crate::workspace::PREFIX)
            && (self.detected.is_none() || self.repo.is_empty() || self.repo.starts_with("local/"))
    }
}

/// The project's record with its code host found again when it is stale
/// (see [`SousMeta::host_stale`]), saved under the project's lock: the
/// board's Setup fixes a record once seen as git only without a step. When
/// another kitchn holds the lock it is not waited for: the record is found
/// again unsaved, and the next start saves it.
pub fn refresh_host(home: &Home, name: &str) -> Result<Option<SousMeta>> {
    let sous = Sous::new(home, name);
    let Some(mut meta) = sous.meta().filter(SousMeta::host_stale) else {
        return Ok(sous.meta());
    };
    let lock = SousLock::for_trigger(&sous.dir(), Trigger::Auto(Cause::Sweep))?;
    // Read again under the lock: a start may have saved it meanwhile.
    if lock.is_some() {
        match sous.meta() {
            Some(m) if m.host_stale() => meta = m,
            other => return Ok(other),
        }
    }
    let (host, found) =
        crate::code_host::CodeHost::detection(&meta.root, crate::account::gh_program());
    meta.repo = host.repo();
    meta.detected = found;
    if lock.is_some() {
        sous.save(&meta)?;
    }
    Ok(Some(meta))
}

/// A Codex sous-chef's session: Codex picks its id, so kitchn tags the first
/// message and finds the session by the tag.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodexSous {
    /// The text in its first message that finds its rollout.
    pub tag: String,
    /// When it started, in seconds since 1970: older rollouts are not looked at.
    pub since: u64,
    /// Codex's session id, once found.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
}

impl CodexSous {
    /// Its session id in Codex's `sessions` folder: the recorded one while
    /// Codex still has it for `root`, else the one found now. `None` (start
    /// fresh) when Codex no longer has it, it is another checkout's, or the
    /// record's start time is out of range.
    fn session(&self, sessions: &Path, root: &Path) -> Option<String> {
        match &self.id {
            Some(id) => {
                crate::codex_session::confirm(sessions, id, root, &self.tag).then(|| id.clone())
            }
            None => crate::codex_session::find(
                sessions,
                root,
                &self.tag,
                UNIX_EPOCH.checked_add(std::time::Duration::from_secs(self.since))?,
            ),
        }
    }
}

/// How a sous-chef opens: its agent's arguments, and whether it resumes.
#[derive(Debug, PartialEq, Eq)]
struct Opening {
    /// Arguments before the model and the first message.
    args: Vec<String>,
    /// It resumes its session; otherwise it gets its brief.
    resumes: bool,
}

/// Whether `meta` is the record of a sous-chef in another checkout than
/// `root` (two checkouts with the same folder name share a record).
fn other_checkout(meta: &SousMeta, root: &Path) -> bool {
    !meta.root.as_os_str().is_empty() && meta.root != root
}

/// How the sous-chef in `meta` opens on `agent` in the checkout `root`,
/// updating `meta`: a session of another agent or another checkout is
/// dropped, a new one gets an id (Claude) or a tag (Codex). `claude_ran` says whether a Claude session id has run;
/// `codex_found` finds a Codex session.
fn opening(
    meta: &mut SousMeta,
    agent: Agent,
    root: &Path,
    label: &str,
    now: u64,
    claude_ran: impl Fn(&str) -> bool,
    codex_found: impl Fn(&CodexSous) -> Option<String>,
) -> Opening {
    if meta.agent.unwrap_or(Agent::Claude) != agent || other_checkout(meta, root) {
        meta.uuid.clear();
        meta.codex = None;
    }
    meta.agent = Some(agent);
    match agent {
        Agent::Claude => {
            if meta.uuid.is_empty() {
                meta.uuid = uuid::Uuid::new_v4().to_string();
            }
            if claude_ran(&meta.uuid) {
                return Opening {
                    args: vec!["--resume".to_owned(), meta.uuid.clone()],
                    resumes: true,
                };
            }
            Opening {
                args: vec![
                    "--session-id".to_owned(),
                    meta.uuid.clone(),
                    "--name".to_owned(),
                    label.to_owned(),
                ],
                resumes: false,
            }
        }
        Agent::Codex => {
            if let Some(c) = meta.codex.as_mut()
                && let Some(id) = codex_found(c)
            {
                c.id = Some(id.clone());
                return Opening {
                    args: vec!["resume".to_owned(), id],
                    resumes: true,
                };
            }
            meta.codex = Some(CodexSous {
                tag: format!("kitchn-sous {}", uuid::Uuid::new_v4()),
                since: now,
                id: None,
            });
            Opening {
                args: Vec::new(),
                resumes: false,
            }
        }
    }
}

/// The task id a sous-chef's tab runs as, and its questions and activity
/// live under: `<project>-sous`, the name lowercased and anything a task id
/// cannot hold made `-`.
pub fn task_id(name: &str) -> Result<TaskId> {
    let clean: String = name
        .chars()
        .map(|c| match c.to_ascii_lowercase() {
            l @ ('a'..='z' | '0'..='9' | '.' | '_' | '-') => l,
            _ => '-',
        })
        .collect();
    Ok(TaskId::fresh(&format!(
        "{}-sous",
        clean.trim_start_matches('.')
    ))?)
}

/// The sous-chef whose tab runs as task `id` ([`task_id`]), if any.
pub fn of_task(home: &Home, id: &str) -> Option<SousMeta> {
    id.strip_suffix("-sous")?;
    let named = |name: &str| task_id(name).is_ok_and(|t| t.as_str() == id);
    fs::read_dir(home.root().join("sous"))
        .ok()?
        .filter_map(std::result::Result::ok)
        .filter_map(|d| d.file_name().to_str().map(str::to_owned))
        .find(|n| named(n))
        .and_then(|n| Sous::new(home, &n).meta())
}

pub struct Sous<'a> {
    home: &'a Home,
    name: String,
}

impl<'a> Sous<'a> {
    /// The sous-chef of the project named `name`.
    pub fn new(home: &'a Home, name: &str) -> Self {
        Self {
            home,
            name: name.to_owned(),
        }
    }

    pub(crate) fn dir(&self) -> PathBuf {
        self.home.root().join("sous").join(&self.name)
    }

    /// The project's name.
    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    /// Its record, if it was ever started.
    pub fn meta(&self) -> Option<SousMeta> {
        fs::read_to_string(self.dir().join("meta.json"))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
    }

    /// Its record, if it was ever started; unlike [`Sous::meta`], one that
    /// cannot be read is an error, not a sous-chef that never was.
    pub fn meta_checked(&self) -> Result<Option<SousMeta>> {
        let path = self.dir().join("meta.json");
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        serde_json::from_str(&text)
            .map(Some)
            .with_context(|| format!("reading {}", path.display()))
    }

    /// Keeps the record of a sous-chef in another checkout, before this one
    /// replaces it: `meta.<that checkout>.json`, next to it.
    fn keep_other(&self, meta: &SousMeta) -> Result<()> {
        let slug = crate::repo::slugify(&meta.root.display().to_string(), 80);
        let path = self.dir().join(format!("meta.{slug}.json"));
        kitchn_core::private::write(&path, serde_json::to_string(meta)?)
            .with_context(|| format!("keeping {}", path.display()))
    }

    pub(crate) fn save(&self, meta: &SousMeta) -> Result<()> {
        let dir = self.dir();
        kitchn_core::private::create_dir_all(&dir)
            .with_context(|| format!("creating {}", dir.display()))?;
        let tmp = dir.join("meta.json.tmp");
        kitchn_core::private::write(&tmp, serde_json::to_string(meta)?)
            .with_context(|| format!("writing {}", tmp.display()))?;
        fs::rename(&tmp, dir.join("meta.json")).context("saving the sous-chef record")
    }

    /// Whether the owner turned it off (`kitchn souschef off`).
    pub fn is_off(&self) -> bool {
        self.dir().join("off").exists()
    }

    pub(crate) fn journal(&self) -> PathBuf {
        self.dir().join("journal.md")
    }

    /// The starts recorded in the window before `now`.
    fn recent_starts(&self, now: u64) -> Vec<u64> {
        fs::read_to_string(self.dir().join("starts"))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.trim().parse().ok())
            .filter(|t| now.saturating_sub(*t) < START_WINDOW)
            .collect()
    }

    /// Whether it started [`MAX_STARTS`] times in the window before `now`.
    pub(crate) fn capped(&self, now: u64) -> bool {
        self.recent_starts(now).len() >= MAX_STARTS
    }

    /// Records a start; refuses past [`MAX_STARTS`] in the window unless
    /// `force`, which allows this one start and keeps the history: the next
    /// start is still counted against the window.
    pub(crate) fn note_start(&self, now: u64, force: bool) -> Result<()> {
        kitchn_core::private::create_dir_all(self.dir())
            .with_context(|| format!("creating {}", self.dir().display()))?;
        let path = self.dir().join("starts");
        let recent = self.recent_starts(now);
        if !force && recent.len() >= MAX_STARTS {
            bail!(
                "the {} sous-chef started {MAX_STARTS} times in 10 minutes; not again (kitchn souschef --force)",
                self.name
            );
        }
        let mut lines: Vec<String> = recent.iter().map(u64::to_string).collect();
        lines.push(now.to_string());
        kitchn_core::private::write(&path, lines.join("\n") + "\n").context("recording the start")
    }
}

/// Whether a Claude session with this id has run (it then has a transcript).
fn session_exists(uuid: &str) -> bool {
    std::env::var_os("HOME")
        .is_some_and(|home| session_in(&PathBuf::from(home).join(".claude/projects"), uuid))
}

/// Whether `projects` (Claude's folder of them) holds a transcript of
/// `uuid` that can be resumed: an empty or unreadable one cannot.
fn session_in(projects: &Path, uuid: &str) -> bool {
    let usable = |path: &Path| {
        fs::File::open(path)
            .and_then(|f| f.metadata())
            .is_ok_and(|m| m.is_file() && m.len() > 0)
    };
    fs::read_dir(projects).is_ok_and(|dirs| {
        dirs.filter_map(std::result::Result::ok)
            .any(|d| usable(&d.path().join(format!("{uuid}.jsonl"))))
    })
}

/// The project behind a folder: its checkout, name, and GitHub name (from the
/// sous-chef's record when there is one, to spare a `gh` call).
pub(crate) fn project(home: &Home, dir: &Path) -> Result<(PathBuf, String, String)> {
    // A workspace folder, or a checkout inside one kitchn new ran on: the workspace.
    let dir = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    if !crate::workspace::members(&dir).is_empty() {
        let name = dir
            .file_name()
            .and_then(|n| n.to_str())
            .context("the workspace has no folder name")?
            .to_owned();
        crate::account::use_project(home, &name)?;
        let slug = format!("{}{name}", crate::workspace::PREFIX);
        return Ok((dir, name, slug));
    }
    let root = PathBuf::from(
        run("git", &["rev-parse", "--show-toplevel"], Some(&dir))
            .with_context(|| format!("not a git checkout or a folder of them: {}", dir.display()))?
            .trim(),
    );
    // A linked worktree (a cook's) is its main checkout's project.
    let root = crate::workspace::main_checkout(&root);
    if let Some(ws) = crate::workspace::holding(home, &root)
        && let Some(parent) = root.parent()
    {
        return project(home, parent).map(|(r, _, s)| (r, ws, s));
    }
    let name = root
        .file_name()
        .and_then(|n| n.to_str())
        .context("checkout has no folder name")?
        .to_owned();
    crate::account::use_project(home, &name)?;
    // A git-only record is found again: it may have a code host now.
    let slug = match Sous::new(home, &name)
        .meta()
        .filter(|m| !m.repo.is_empty() && !m.repo.starts_with("local/"))
        .map(|m| m.repo)
    {
        Some(s) => s,
        None => crate::code_host::CodeHost::detect(&root, crate::account::gh_program()).repo(),
    };
    Ok((root, name, slug))
}

/// The code host all of a workspace's repositories share, else "mixed".
fn one_kind(members: &[(String, crate::code_host::CodeHost)]) -> String {
    let mut kinds: Vec<&str> = members.iter().map(|(_, h)| h.kind()).collect();
    kinds.dedup();
    match kinds.as_slice() {
        [one] => (*one).to_owned(),
        _ => "mixed".to_owned(),
    }
}

/// A workspace's repositories and where each is hosted; empty for a repository.
fn workspace_members(root: &Path, slug: &str) -> Vec<(String, crate::code_host::CodeHost)> {
    if !slug.starts_with(crate::workspace::PREFIX) {
        return Vec::new();
    }
    crate::workspace::members(root)
        .into_iter()
        .filter_map(|m| {
            let name = m.file_name()?.to_str()?.to_owned();
            Some((
                name,
                crate::code_host::CodeHost::detect(&m, crate::account::gh_program()),
            ))
        })
        .collect()
}

fn brief(home: &Home, sous: &Sous<'_>, root: &Path, slug: &str) -> Result<String> {
    let standards_dir = install_standards(home.root())?;
    let members = workspace_members(root, slug);
    let memory = crate::memory::for_project_brief(home, &sous.name, kitchn_core::MemoryFile::Sous);
    Ok(Briefs::new()?.render(
        "sous.md",
        &SousBrief {
            subagent_cap: crate::launch::subagent_cap(home, root, kitchn_core::RunRole::SousChef),
            owner: kitchn_core::Config::load(home)?.owner,
            slug: slug.to_owned(),
            name: sous.name.clone(),
            root: root.display().to_string(),
            journal: sous.journal().display().to_string(),
            kitchn: kitchn_exe(),
            role_card: role_card(Card::SousChef),
            standards_dir: standards_dir.display().to_string(),
            standards: standards_for(Reader::SousChef, root)
                .into_iter()
                .map(String::from)
                .collect(),
            host: if members.is_empty() {
                crate::code_host::CodeHost::from_repo(slug, crate::account::gh_program())
                    .kind()
                    .to_owned()
            } else {
                one_kind(&members)
            },
            skills: kitchn_core::Config::load(home)
                .map_or_default(|c| c.for_project(&sous.name).skills),
            members: members
                .iter()
                .map(|(name, host)| format!("{name} · {}", host.describe()))
                .collect(),
        },
        &memory,
    )?)
}

/// What [`ensure_board`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BoardKept {
    /// Running, left alone, or waiting out its back-off: nothing done.
    Kept,
    /// A new board pane was opened.
    Added,
    /// The board ran a binary an install replaced: closed and opened again,
    /// and the new one says it runs.
    Restarted,
    /// As [`Self::Restarted`], but the new one has not said it runs.
    Unconfirmed,
}

/// Why a board is being opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BoardFor {
    /// Keep-alive of a sous-chef already open: held by the board's back-off.
    Keep,
    /// The new tab of a sous-chef just started: that start was admitted
    /// under the sous-chef's own cap, so the board comes with it at once
    /// (still counted).
    Start,
}

/// The project's board above the sous-chef, as the tab's main pane (the top
/// two thirds; the agent keeps the bottom third). A board that is gone, or
/// idle in its pane (it exited, or Rex restored only a shell there), is
/// replaced; one that has not identified itself for [`board_keep::GRACE`]
/// gets a new board beside it, its pane left alone. Every such opening is
/// counted before anything is closed or opened and backs off; the
/// sous-chef is told once when it keeps failing. A running board whose
/// binary was replaced is replaced too, uncounted: it did not fail, and the
/// next one runs the file that is there now.
fn ensure_board(
    rex: &RexCli,
    home: &Home,
    sous: &Sous<'_>,
    meta: &mut SousMeta,
    why: BoardFor,
) -> Result<BoardKept> {
    let (Some(block), Some(window)) = (meta.block.clone(), meta.window.clone()) else {
        return Ok(BoardKept::Kept);
    };
    let dir = sous.dir();
    let now = unix_now();
    let mut relaunches = Relaunches::load(&dir)?;
    let state = board_keep::board(
        rex,
        home,
        sous.name(),
        meta.board_block.as_ref(),
        meta.board_nonce.as_deref(),
        now,
    );
    let close_old = match state {
        Running::Ours
            if board_keep::board_outdated(
                home,
                sous.name(),
                meta.board_block.as_ref(),
                meta.board_nonce.as_deref(),
            ) =>
        {
            relaunches.seen_not_running().save(&dir)?;
            open_board(rex, home, sous, meta, (&block, &window), true)?;
            let runs = match (&meta.board_block, &meta.board_nonce) {
                (Some(board), Some(nonce)) => {
                    board_identified(rex, home, sous.name(), board, nonce, RESTART_WAIT)
                }
                _ => false,
            };
            return Ok(if runs {
                BoardKept::Restarted
            } else {
                BoardKept::Unconfirmed
            });
        }
        Running::Ours => {
            relaunches.seen_running(now).save(&dir)?;
            return Ok(BoardKept::Kept);
        }
        // Rex could not say: looked at again later.
        Running::Unknown => {
            relaunches.seen_not_running().save(&dir)?;
            return Ok(BoardKept::Kept);
        }
        Running::Unidentified => {
            relaunches = relaunches.seen_unidentified(now);
            relaunches.save(&dir)?;
            if !board_keep::board_overdue(
                home,
                sous.name(),
                meta.board_block.as_ref(),
                meta.board_nonce.as_deref(),
                &relaunches,
                now,
            ) {
                return Ok(BoardKept::Kept);
            }
            // Never closed on a guess: a new board opens beside it.
            false
        }
        Running::Missing => false,
        Running::Idle { .. } => true,
    };
    if why == BoardFor::Keep && !relaunches.may(now) {
        return Ok(BoardKept::Kept);
    }
    let relaunches = relaunches.after_relaunch(now);
    relaunches.save(&dir)?;
    tell_board_keeps_exiting(home, sous, &relaunches)?;
    open_board(rex, home, sous, meta, (&block, &window), close_old)?;
    Ok(BoardKept::Added)
}

/// Opens a new board above the sous-chef's pane (`block`, in the tab
/// `window`) and records it, in place of the one recorded, whose pane is
/// closed when `close_old` says so. A share the app evened out is then put
/// right in place; the board is open and recorded by then, so it stays
/// whatever comes of that, and the feed says what did not work.
fn open_board(
    rex: &RexCli,
    home: &Home,
    sous: &Sous<'_>,
    meta: &mut SousMeta,
    (block, window): (&BlockId, &str),
    close_old: bool,
) -> Result<()> {
    if let Some(old) = meta.board_block.take() {
        if close_old {
            rex.close_block(&old)?;
        }
        meta.board_nonce = None;
        sous.save(meta)?;
    }
    let share = kitchn_core::Config::load(home).map_or(80, |c| c.board_share.clamp(20, 90));
    let root = meta.root.clone();
    let nonce = uuid::Uuid::new_v4().to_string();
    let pane = rex.open(&board_launch(
        home, sous, &root, block, window, share, &nonce,
    )?)?;
    record_board(rex, sous, meta, &pane.block, &nonce)?;
    let fault = match share_settles(rex, home, sous.name(), (&pane.block, &nonce), share) {
        Ok(Split::Held) => None,
        Ok(Split::Wrong) => put_share_right(rex, &pane.block, block, share),
        Err(e) => Some(format!(
            "the share of its new board pane was not read: {e:#}"
        )),
    };
    if let Some(said) = fault {
        keepalive::note(home, sous.name(), kitchn_core::ActivityKind::Event, &said);
    }
    Ok(())
}

/// Gives `board` its `share` of the split above `agent`, in place, and reads
/// it back; what to tell the feed when it does not have it. Read back after
/// a failed call too: one that was not answered may still have been done.
fn put_share_right(rex: &RexCli, board: &BlockId, agent: &BlockId, share: u8) -> Option<String> {
    let asked = rex.resize_split(board, agent, share);
    let why = match (rex.placed(board), asked) {
        (Ok(now), _) if in_share(now, share) => return None,
        (_, Err(e)) => format!("Rex did not set it: {e:#}"),
        (Ok(_), Ok(())) => "Rex took the new share but does not show it".to_owned(),
        (Err(e), Ok(())) => format!("the share set was not read back: {e:#}"),
    };
    Some(format!(
        "its new board pane may not have its {share} percent of the tab, and is left open: {why}"
    ))
}

/// How the split that made a new board stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Split {
    /// At the share asked, or not in a split any more.
    Held,
    /// At another share.
    Wrong,
}

/// How the board just opened in `block` with `nonce` is split, once that
/// can no longer change. Rex keeps the share asked for in the tab's layout,
/// whether or not the tab is shown; an app showing the tab may then even
/// the split out (its Autobalance setting), and asks for the pane's size.
/// So a size is waited for only in a pane an app has claimed: in a tab no
/// app shows, none comes and the share stays.
fn share_settles(
    rex: &RexCli,
    home: &Home,
    project: &str,
    (block, nonce): (&BlockId, &str),
    share: u8,
) -> Result<Split> {
    let first = rex.placed(block)?;
    if in_share(first, share) && !first.is_some_and(|p| p.active) {
        return Ok(Split::Held);
    }
    // The board's own start gives an app showing the tab the time to claim
    // the pane and even it out; one that never says it runs is judged too.
    board_identified(rex, home, project, block, nonce, RESIZE_WAIT);
    let until = std::time::Instant::now() + SIZE_WAIT;
    let mut sized = false;
    loop {
        // Read again once the size came: the share may have been evened
        // out meanwhile.
        let now = rex.placed(block)?;
        if !in_share(now, share) {
            return Ok(Split::Wrong);
        }
        let claimed = now.is_some_and(|p| p.owned);
        if sized || !claimed || std::time::Instant::now() >= until {
            return Ok(Split::Held);
        }
        sized = rex.sized(block)?;
        if !sized {
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
    }
}

/// The board's pane, split above the agent's `block` at `share` percent,
/// launched with `nonce`: each opening its own, so only the board launched
/// with it can say it is this one.
fn board_launch(
    home: &Home,
    sous: &Sous<'_>,
    root: &Path,
    block: &BlockId,
    window: &str,
    share: u8,
    nonce: &str,
) -> Result<Launch> {
    let mut env = board_tab_env(home, &format!("{}-board", sous.name), root)?;
    env.push((board_keep::BOARD_NONCE.to_owned(), nonce.to_owned()));
    Ok(Launch {
        title: format!("board · {}", sous.name),
        cwd: root.to_owned(),
        env,
        command: tab_command(&kitchn_exe(), &["board".into(), sous.name.clone()]),
        place: Place::Split {
            anchor: block.clone(),
            window: window.to_owned(),
            direction: SplitDirection::Above,
            // Rex gives the new pane (the board) this share.
            ratio: share,
        },
    })
}

/// Records the board just opened in `block` with `nonce`, before anything
/// else is asked of Rex: a run stopped from there finds this board, not a
/// missing one. A pane that cannot be recorded is closed (that pane only),
/// so no split is left behind unused.
fn record_board(
    rex: &RexCli,
    sous: &Sous<'_>,
    meta: &mut SousMeta,
    block: &BlockId,
    nonce: &str,
) -> Result<()> {
    meta.board_block = Some(block.clone());
    meta.board_nonce = Some(nonce.to_owned());
    if let Err(e) = sous.save(meta) {
        let _ = rex.close_block(block);
        meta.board_block = None;
        meta.board_nonce = None;
        return Err(e);
    }
    Ok(())
}

/// How long a board opened in place of an outdated one has to say it runs.
const RESTART_WAIT: std::time::Duration = std::time::Duration::from_secs(10);
/// How long an app that has claimed a new board's pane has to size it.
const SIZE_WAIT: std::time::Duration = std::time::Duration::from_secs(15);
/// How long a new board in a tab that may be shown has to say it runs,
/// before its split is judged.
const RESIZE_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// Whether the board just opened in `block` with `nonce` says it runs
/// there, waiting up to `patience` for its first record.
fn board_identified(
    rex: &RexCli,
    home: &Home,
    project: &str,
    block: &BlockId,
    nonce: &str,
    patience: std::time::Duration,
) -> bool {
    let until = std::time::Instant::now() + patience;
    loop {
        let state = board_keep::board(rex, home, project, Some(block), Some(nonce), unix_now());
        if state == Running::Ours {
            return true;
        }
        if std::time::Instant::now() >= until {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
}

/// Once a board has been relaunched [`board_keep::TELL_AFTER`] times
/// without running steadily, queues one line for the sous-chef saying so.
fn tell_board_keeps_exiting(home: &Home, sous: &Sous<'_>, relaunches: &Relaunches) -> Result<()> {
    if !relaunches.due_telling() {
        return Ok(());
    }
    let line = format!(
        "kitchn: the {name} board keeps exiting ({n} relaunches); the next try is in {m} min. Run kitchn board {name} in its pane to see why.",
        name = sous.name(),
        n = relaunches.attempts,
        m = relaunches.next_in_minutes(),
    );
    // Keyed by the incident: should kitchn stop before `told` is saved, the
    // next try queues the same key again, not a second line.
    let key = crate::outbox::Key::board_exits(&task_id(sous.name())?, relaunches.since)?;
    crate::outbox::queue(
        home,
        sous,
        &key,
        &crate::outbox::Sender::Kitchn(crate::outbox::Source::Heartbeat),
        &line,
    )?;
    Relaunches {
        told: true,
        ..relaunches.clone()
    }
    .save(&sous.dir())
}

/// Whether a board standing at `placed` needs nothing done about its
/// `share`. A pane no tab lists is gone, and one alone in its tab has no
/// split: nothing to put right. The next keep-alive pass finds a missing
/// board.
fn in_share(placed: Option<Placed>, share: u8) -> bool {
    placed
        .and_then(|p| p.share)
        .is_none_or(|got| share_holds(got, share))
}

/// Whether a board with the fraction `got` of its split is within ten
/// points of `share` percent.
fn share_holds(got: f64, share: u8) -> bool {
    (got * 100.0 - f64::from(share)).abs() <= 10.0
}

/// Starts or reopens the project's sous-chef for the owner; `first` rides in
/// its first message so events that woke it are not typed into a Claude still
/// starting. `Ok(false)` when it is off.
pub fn ensure(dir: &Path, first: Option<&str>, force: bool) -> Result<bool> {
    ensure_by(dir, first, force, Trigger::Owner).map(|e| e != Ensured::Off)
}

/// [`ensure`] for `trigger`; then, with the project's lock free again, the
/// agent's trust prompt accepted in a folder the owner told kitchn to use.
pub fn ensure_by(
    dir: &Path,
    first: Option<&str>,
    force: bool,
    trigger: Trigger,
) -> Result<Ensured> {
    let ensured = ensure_locked(dir, first, force, trigger)?;
    let patience = match ensured {
        Ensured::Off | Ensured::Busy | Ensured::Waiting | Ensured::Capped => return Ok(ensured),
        Ensured::Open | Ensured::BoardAdded | Ensured::BoardRestarted => std::time::Duration::ZERO,
        Ensured::Resumed | Ensured::Fresh | Ensured::FreshNoSession => crate::trust::START_WAIT,
    };
    let home = Home::from_env()?;
    let (_, name, _) = project(&home, dir)?;
    let sous = Sous::new(&home, &name);
    crate::trust::accept_for_sous(&home, &RexCli::from_env(), &sous, patience);
    Ok(ensured)
}

/// [`ensure_by`], holding the project's lock: keep-alive gives way
/// to another kitchn at work on it, and past the start cap raises the notice
/// instead of failing. Each start is recorded in its activity with the trigger.
fn ensure_locked(
    dir: &Path,
    first: Option<&str>,
    force: bool,
    trigger: Trigger,
) -> Result<Ensured> {
    let home = Home::from_env()?;
    let rex = RexCli::from_env();
    let (root, name, slug) = project(&home, dir)?;
    let sous = Sous::new(&home, &name);
    let Some(lock) = SousLock::for_trigger(&sous.dir(), trigger)? else {
        return Ok(Ensured::Busy);
    };
    let held = crate::outbox::Held::by(&lock);
    // Checked under the lock, which `off` takes too.
    if sous.is_off() {
        eprintln!(
            "kitchn: the {name} sous-chef is off (kitchn souschef on -C {})",
            root.display()
        );
        return Ok(Ensured::Off);
    }
    // Memory proposals made while it was down, never told.
    let untold = crate::memory::untold_events(&home, &name);
    let first_start = sous.meta().is_none();
    let mut meta = sous.meta().unwrap_or_default();
    let slug = if slug.starts_with(crate::workspace::PREFIX) || !(first_start || meta.host_stale())
    {
        slug
    } else {
        // Found again and recorded, under the lock: a project once seen as
        // git only gets its code host without a manual step.
        let (host, found) =
            crate::code_host::CodeHost::detection(&root, crate::account::gh_program());
        meta.repo = host.repo();
        meta.detected = found;
        if !first_start {
            sous.save(&meta)?;
        }
        meta.repo.clone()
    };
    match board_keep::agent(&rex, &home, &name, meta.block.as_ref()) {
        // Its own record, and Rex shows no program there now: recovered
        // like a missing pane, once its account lets it start again.
        Running::Idle { .. } => {
            crate::launch::check_sous(&home, &name, &root, &slug, meta.github_account.clone())?;
            close_idle_agent_pane(&rex, &home, &sous, &mut meta)?;
        }
        Running::Missing | Running::Ours | Running::Unidentified | Running::Unknown => {}
    }
    if present(&rex, meta.block.as_ref())? {
        let ensured = keep_open(&rex, &home, &sous, &mut meta, trigger)?;
        if trigger.brings_the_watcher() {
            ensure_watcher(&home, &meta, &kitchn_exe())?;
        }
        tell_open(&home, &rex, &sous, &untold, &held)?;
        return Ok(ensured);
    }
    let now = unix_now();
    match pending_start(&rex, &meta, trigger, now)? {
        Pending::None => {}
        Pending::Wait => return Ok(Ensured::Waiting),
        Pending::Adopt(pane) => {
            meta.window = Some(pane.window);
            meta.block = Some(pane.block);
            sous.save(&meta)?;
            let ensured = keep_open(&rex, &home, &sous, &mut meta, trigger)?;
            if trigger.brings_the_watcher() {
                ensure_watcher(&home, &meta, &kitchn_exe())?;
            }
            tell_open(&home, &rex, &sous, &untold, &held)?;
            return Ok(ensured);
        }
    }
    // Refused before a start is counted or anything of the last one closed.
    crate::launch::check_sous(&home, &name, &root, &slug, meta.github_account.clone())?;
    if !admit(&home, &sous, now, force, trigger)? {
        return Ok(Ensured::Capped);
    }
    close_old_board(&rex, &home, &sous, &mut meta)?;
    // Notes its last opening message gave, never seen received (its agent
    // exited at once, say): given again in this one.
    match crate::changes::settle_given(&home, &rex, &sous, None)? {
        crate::changes::Receipt::Clear => {}
        crate::changes::Receipt::Unconfirmed => crate::changes::forget_given(&sous)?,
    }
    let moment = if first_start {
        Moment::FirstStart
    } else {
        Moment::Start
    };
    let notes = crate::changes::Notes::for_sous(&home, &sous, moment, &held);
    // Proposals wait in its outbox until its opening message is received.
    queue_untold(&home, &sous, &untold)?;
    let first = first_with_notes(first, &notes);
    Start {
        home: &home,
        rex: &rex,
        sous: &sous,
        root,
        slug,
        trigger,
        notes: &notes,
    }
    .run(meta, first.as_deref(), now)
}

/// A starting sous-chef's first message: `first`, then its notes' lines.
fn first_with_notes(first: Option<&str>, notes: &crate::changes::Notes) -> Option<String> {
    let lines: Vec<&str> = first.into_iter().chain(notes.lines()).collect();
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// Queues what an open sous-chef was not told (proposals made while it
/// was down, the update note) and drains its outbox, under its lock.
fn tell_open(
    home: &Home,
    rex: &RexCli,
    sous: &Sous<'_>,
    untold: &[(kitchn_core::ProposalId, String)],
    held: &crate::outbox::Held<'_>,
) -> Result<()> {
    queue_untold(home, sous, untold)?;
    let notes = crate::changes::Notes::for_sous(home, sous, Moment::Open, held);
    if let Some((note, v)) = notes.news() {
        crate::outbox::queue(
            home,
            sous,
            &crate::outbox::Key::News(v),
            &crate::outbox::Sender::Kitchn(crate::outbox::Source::Update),
            note,
        )?;
    } else if let Some(v) = notes.settled() {
        crate::changes::mark_announced(sous, v)?;
    }
    crate::outbox::drain_held(home, rex, sous, held).map(drop)
}

/// Puts proposals the sous-chef was not told about in its outbox.
fn queue_untold(
    home: &Home,
    sous: &Sous<'_>,
    untold: &[(kitchn_core::ProposalId, String)],
) -> Result<()> {
    untold.iter().try_for_each(|(id, line)| {
        crate::outbox::queue(
            home,
            sous,
            &crate::outbox::Key::Proposal(id.clone()),
            &crate::outbox::Sender::Kitchn(crate::outbox::Source::Memory),
            line,
        )
    })
}

/// How long keep-alive leaves a start that recorded no pane to finish:
/// Rex may still be opening it.
pub const START_GRACE_SECS: u64 = 120;

/// The label of a sous-chef's tab.
fn tab_label(name: &str) -> String {
    format!("sous-chef · {name}")
}

/// What to do about a start that did not finish (`starting` set, no pane
/// recorded): its pane may be open all the same.
#[derive(Debug, PartialEq, Eq)]
enum Pending {
    /// No such start: open one.
    None,
    /// Younger than [`START_GRACE_SECS`], on keep-alive's own initiative:
    /// leave it to finish.
    Wait,
    /// The one pane labelled as this sous-chef in its session: adopt it.
    Adopt(Pane),
}

/// Reads a start that did not finish before opening another: on keep-alive
/// it waits [`START_GRACE_SECS`], then (or at once for the owner) adopts the
/// one pane labelled as this sous-chef in the project's session. Several
/// such panes, or a session Rex cannot list, are an error rather than a
/// second sous-chef. The pane is looked for on the server the start opened
/// it on, and that server is recorded for it.
fn pending_start(rex: &RexCli, meta: &SousMeta, trigger: Trigger, now: u64) -> Result<Pending> {
    let Some(since) = meta.starting.as_deref().filter(|_| meta.block.is_none()) else {
        return Ok(Pending::None);
    };
    // An unreadable time counts as old: it is no reason to wait forever.
    let young = kitchn_core::unix_from_utc(since)
        .is_some_and(|at| now.saturating_sub(at) < START_GRACE_SECS);
    let auto = matches!(trigger, Trigger::Auto(_));
    if young && auto {
        return Ok(Pending::Wait);
    }
    let rex = &match &meta.starting_on {
        // Its pane may run on a server that cannot be told: no second one.
        Some(server) => rex.speaking_to(kitchn_core::RexServer::new(server).with_context(|| {
            format!(
                "cannot tell where the {0} sous-chef was starting, so no other is started: \
                 correct starting_on in sous/{0}/meta.json, or remove it if that start left no pane",
                meta.name
            )
        })?),
        None => rex.clone(),
    };
    let session = match repo_place(rex, &meta.name)? {
        Place::Tab { session } => session,
        // No session for the project: no pane of it can be open.
        Place::NewSession { .. } | Place::Split { .. } => return Ok(Pending::None),
    };
    let label = tab_label(&meta.name);
    let panes = rex
        .titled_panes(&session, &label)?
        .with_context(|| format!("rex could not list the panes of session {session}"))?;
    match <[Pane; 1]>::try_from(panes) {
        Ok([pane]) => {
            rex.record(&pane.block)?;
            Ok(Pending::Adopt(pane))
        }
        Err(panes) if panes.is_empty() => Ok(Pending::None),
        Err(panes) => bail!(
            "{} panes are labelled \"{label}\": close the extra ones, then kitchn souschef",
            panes.len()
        ),
    }
}

/// One start of a sous-chef whose pane is gone, under its lock.
struct Start<'a> {
    home: &'a Home,
    rex: &'a RexCli,
    sous: &'a Sous<'a>,
    root: PathBuf,
    slug: String,
    trigger: Trigger,
    /// The notes in its opening message, recorded before its pane opens
    /// and received once its agent is seen running.
    notes: &'a crate::changes::Notes,
}

impl Start<'_> {
    /// Opens it, saving a `starting` record before Rex opens the pane and
    /// the pane as soon as Rex returns it; notes the start before the board.
    fn run(self, mut meta: SousMeta, first: Option<&str>, now: u64) -> Result<Ensured> {
        let (home, sous) = (self.home, self.sous);
        let name = sous.name().to_owned();
        if meta.starting.is_some() {
            keepalive::note(
                home,
                &name,
                kitchn_core::ActivityKind::Event,
                "a start that did not finish left no pane: starting again",
            );
        }
        if !sous.journal().is_file() {
            kitchn_core::private::write(
                sous.journal(),
                format!("# Sous-chef journal: {}\n\n", self.slug),
            )
            .context("starting the journal")?;
        }
        let label = tab_label(&name);
        let (agent, model) = kitchn_core::Config::load(home)?.for_project(&name).worker(
            kitchn_core::Post::SousChef,
            None,
            None,
            Agent::Claude,
        );
        let had_session = has_own_session(&meta, &self.root, agent);
        if other_checkout(&meta, &self.root) {
            sous.keep_other(&meta)?;
            say(&format!(
                "The {name} sous-chef's record is from {}: it starts fresh here",
                meta.root.display()
            ));
        }
        let had_codex = meta.codex.is_some() && meta.agent == Some(Agent::Codex);
        let sessions = crate::codex_session::sessions_dir();
        let open = opening(
            &mut meta,
            agent,
            &self.root,
            &label,
            now,
            session_exists,
            |c| c.session(sessions.as_deref()?, &self.root),
        );
        let github_account = account_of(home, &name, &self.slug)?;
        let ensured = started(sous, open.resumes, had_session, self.trigger)?;
        let prompt = self.prompt(&meta, open.resumes, first, had_codex)?;
        meta = SousMeta {
            name: name.clone(),
            root: self.root.clone(),
            repo: self.slug.clone(),
            block: None,
            board_block: None,
            starting: Some(now_utc()),
            github_account: meta.github_account.take().or(github_account),
            starting_on: self.rex.server_address()?.map(|s| s.as_str().to_owned()),
            fresh_start: (ensured == Ensured::FreshNoSession).then(now_utc),
            ..meta
        };
        sous.save(&meta)?;
        // Before the pane opens: the agent's first hook event comes after.
        self.notes.record_given(sous)?;
        let pane = Interactive {
            title: label,
            cwd: &self.root,
            worker: crate::launch::Worker::new(
                &task_id(&name)?,
                kitchn_core::RunRole::SousChef,
                agent,
                model,
            ),
            args: open.args,
            prompt,
            place: repo_place(self.rex, &name)?,
        }
        .open(self.rex, home)?;
        meta.window = Some(pane.window);
        meta.block = Some(pane.block);
        meta.started_at = Some(now_utc());
        sous.save(&meta)?;
        note_started(home, &name, self.trigger, ensured);
        ensure_board(self.rex, home, sous, &mut meta, BoardFor::Start)?;
        if self.trigger.brings_the_watcher() {
            ensure_watcher(home, &meta, &kitchn_exe())?;
        }
        meta.starting = None;
        meta.starting_on = None;
        sous.save(&meta)?;
        say(&format!("Started the {name} sous-chef"));
        Ok(ensured)
    }

    /// Its first message: a resumed one is told it was reopened; a fresh one
    /// gets its brief (kept for `kitchn brief`).
    fn prompt(
        &self,
        meta: &SousMeta,
        resumes: bool,
        first: Option<&str>,
        had_codex: bool,
    ) -> Result<String> {
        if resumes {
            let text = "You were reopened. Read your journal, run kitchn status, and carry on.";
            return Ok(first.map_or_else(|| text.to_owned(), |f| format!("{text} {f}")));
        }
        let mut text = brief(self.home, self.sous, &self.root, &self.slug)?;
        kitchn_core::private::write(self.sous.dir().join("brief.md"), &text)
            .context("writing the sous-chef brief")?;
        if let Some(c) = &meta.codex {
            text = format!("{text}\n\n(kitchn tags this session: {})", c.tag);
        }
        if let Some(f) = first {
            text = format!("{text}\n\n{f}");
        }
        if had_codex {
            say(&format!(
                "No Codex session found for the {} sous-chef: it starts fresh from its brief and journal",
                self.sous.name()
            ));
        }
        Ok(text)
    }
}

/// The watcher carries the sous-chef's events: starts it in the background
/// when it is not running, and restarts it when its binary was replaced,
/// whether the sous-chef was just started or was already open.
fn ensure_watcher(home: &Home, meta: &SousMeta, exe: &str) -> Result<()> {
    match &meta.block {
        Some(_) => crate::watch::start_with(home, exe).context("starting the watcher"),
        None => Ok(()),
    }
}

/// An open sous-chef: its Codex session noted, its board re-added if gone.
fn keep_open(
    rex: &RexCli,
    home: &Home,
    sous: &Sous<'_>,
    meta: &mut SousMeta,
    trigger: Trigger,
) -> Result<Ensured> {
    if meta.starting.take().is_some() {
        meta.starting_on = None;
        // A start that stopped after Rex opened its pane: that pane is it.
        sous.save(meta)?;
        keepalive::note(
            home,
            sous.name(),
            kitchn_core::ActivityKind::Event,
            &format!("adopted the pane of a start that did not finish (by {trigger})"),
        );
    }
    record_codex_session(sous, meta)?;
    let ensured = match ensure_board(rex, home, sous, meta, BoardFor::Keep)? {
        BoardKept::Kept => return Ok(Ensured::Open),
        BoardKept::Added => Ensured::BoardAdded,
        BoardKept::Restarted => {
            eprintln!(
                "kitchn: restarted the {} board on the installed kitchn",
                sous.name()
            );
            Ensured::BoardRestarted
        }
        BoardKept::Unconfirmed => {
            let said = format!(
                "its board was opened again on the installed kitchn, but did not say it runs in {} s",
                RESTART_WAIT.as_secs()
            );
            keepalive::note(home, sous.name(), kitchn_core::ActivityKind::Event, &said);
            bail!(
                "the {} sous-chef: {said}; the next keep-alive pass looks again",
                sous.name()
            );
        }
    };
    note_started(home, sous.name(), trigger, ensured);
    Ok(ensured)
}

/// Closes the sous-chef's pane where Rex confirms nothing runs (restored as
/// a bare login shell, or its agent exited), so the start that follows
/// opens it again (its board, left alone in that tab, is closed by
/// [`close_old_board`]).
fn close_idle_agent_pane(
    rex: &RexCli,
    home: &Home,
    sous: &Sous<'_>,
    meta: &mut SousMeta,
) -> Result<()> {
    if let Some(b) = meta.block.take() {
        rex.close_block(&b)?;
        sous.save(meta)?;
        keepalive::note(
            home,
            sous.name(),
            kitchn_core::ActivityKind::Event,
            "its pane holds no agent (restored as a shell, or exited): closed, to reopen it",
        );
    }
    Ok(())
}

/// Forgets the board recorded with a sous-chef whose own pane is gone (the
/// new tab brings its own), closing its pane only when that board
/// identified itself (running, or idle by its own record): anything else
/// there is left open.
fn close_old_board(rex: &RexCli, home: &Home, sous: &Sous<'_>, meta: &mut SousMeta) -> Result<()> {
    let state = board_keep::board(
        rex,
        home,
        sous.name(),
        meta.board_block.as_ref(),
        meta.board_nonce.as_deref(),
        unix_now(),
    );
    let Some(board) = meta.board_block.take() else {
        return Ok(());
    };
    meta.board_nonce = None;
    match state {
        Running::Ours | Running::Idle { .. } => {
            rex.close_block(&board)?;
        }
        Running::Missing => {}
        Running::Unidentified | Running::Unknown => keepalive::note(
            home,
            sous.name(),
            kitchn_core::ActivityKind::Event,
            "its old board pane did not identify itself: left open",
        ),
    }
    Ok(())
}

/// Records a start at `now`, or for keep-alive past the cap raises the
/// notice (once) and says no; the owner's start past the cap fails.
fn admit(home: &Home, sous: &Sous<'_>, now: u64, force: bool, trigger: Trigger) -> Result<bool> {
    if !force && sous.capped(now) {
        match trigger {
            Trigger::Auto(_) => {
                keepalive::raise_notice(home, sous.name())?;
                return Ok(false);
            }
            Trigger::Owner | Trigger::Answer | Trigger::Refresh => {}
        }
    }
    sous.note_start(now, force)?;
    Ok(true)
}

/// Whether `meta` holds a session of its own to resume on `agent` in `root`:
/// same agent, same checkout.
fn has_own_session(meta: &SousMeta, root: &Path, agent: Agent) -> bool {
    !other_checkout(meta, root)
        && meta.agent.unwrap_or(Agent::Claude) == agent
        && match agent {
            Agent::Claude => !meta.uuid.is_empty(),
            Agent::Codex => meta.codex.is_some(),
        }
}

/// How the start went; a session that could not be resumed is said in the
/// journal, so the fresh sous-chef reads why.
fn started(sous: &Sous<'_>, resumes: bool, had_session: bool, trigger: Trigger) -> Result<Ensured> {
    let ensured = match (resumes, had_session) {
        (true, _) => Ensured::Resumed,
        (false, true) => Ensured::FreshNoSession,
        (false, false) => Ensured::Fresh,
    };
    if ensured == Ensured::FreshNoSession {
        note_in_journal(
            &sous.journal(),
            &format!(
                "{}: kitchn could not resume your earlier session (reopened by {trigger}); you started fresh from your brief.",
                now_utc()
            ),
        )?;
    }
    Ok(ensured)
}

/// Records a start or a re-added board in the sous-chef's activity.
fn note_started(home: &Home, name: &str, trigger: Trigger, ensured: Ensured) {
    if let Some(text) = keepalive::started_note(trigger, ensured) {
        keepalive::note(home, name, kitchn_core::ActivityKind::Event, &text);
    }
}

/// Appends `line` to the journal, as an item of its own.
fn note_in_journal(journal: &Path, line: &str) -> Result<()> {
    kitchn_core::private::append_line(journal, &format!("\n- {line}"))
        .with_context(|| format!("writing {}", journal.display()))
}

/// Records a running Codex sous-chef's session id once its rollout shows.
fn record_codex_session(sous: &Sous<'_>, meta: &mut SousMeta) -> Result<()> {
    if meta.agent != Some(Agent::Codex) {
        return Ok(());
    }
    let Some(c) = meta.codex.as_mut().filter(|c| c.id.is_none()) else {
        return Ok(());
    };
    let Some(id) = crate::codex_session::sessions_dir().and_then(|d| c.session(&d, &meta.root))
    else {
        return Ok(());
    };
    c.id = Some(id);
    sous.save(meta)
}

/// Tells the sous-chef a line through its outbox ([`crate::outbox`]); a
/// closed one is reopened with the line in its opening message. A line it
/// cannot take now (busy, opening message not yet received) waits there
/// for the next drain.
pub fn tell(dir: &Path, from: &crate::outbox::Sender, text: &str) -> Result<()> {
    tell_how(dir, from, text).map(drop)
}

/// The variable kitchn's own processes set to name themselves when they
/// run `kitchn souschef notice` (the watcher sets `watcher`). Internal, not
/// a flag: no task's brief or help mentions it.
pub const CALLER_VAR: &str = "KITCHN_CALLER";

/// `kitchn souschef notice --from SOURCE TEXT`: one of kitchn's own lines
/// (the Rex watcher's events), typed as written: no message id, never from
/// the owner. A closed sous-chef is reopened with it. Accepted only from the
/// kitchn process that names that source in [`CALLER_VAR`], and never from
/// a task's run (`KR_TASK`).
///
/// # Errors
/// When the caller is a task or not that kitchn process, else as [`tell`].
pub fn run_notice(dir: &Path, source: crate::outbox::Source, text: &str) -> Result<()> {
    notice_caller(
        source,
        std::env::var("KR_TASK").ok().as_deref(),
        std::env::var(CALLER_VAR).ok().as_deref(),
    )?;
    let delivery = tell_how(dir, &crate::outbox::Sender::Kitchn(source), text)?;
    match delivery {
        Delivery::Told | Delivery::Queued => Ok(()),
        Delivery::Off => {
            eprintln!("kitchn: the sous-chef is off: the {source} line was not kept");
            Ok(())
        }
    }
}

/// Refuses a notice from a task (`KR_TASK`), or from anything but the
/// kitchn process that names `source` in [`CALLER_VAR`].
fn notice_caller(
    source: crate::outbox::Source,
    kr_task: Option<&str>,
    caller: Option<&str>,
) -> Result<()> {
    if let Some(task) = kr_task.filter(|t| !t.is_empty()) {
        bail!("task {task} cannot speak as kitchn: send a message with kitchn souschef tell");
    }
    match caller.map(str::parse::<crate::outbox::Source>) {
        Some(Ok(c)) if c == source => Ok(()),
        Some(Ok(_) | Err(_)) | None => bail!(
            "only kitchn's {source} sends its notices: send a message with kitchn souschef tell"
        ),
    }
}

/// What became of a line for the sous-chef.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    /// Typed into its tab, or in the opening message of a tab it reopened.
    Told,
    /// Waiting in its outbox: typed once it can take it.
    Queued,
    /// It is off: nothing was sent or kept.
    Off,
}

/// [`tell`], saying what became of the line.
///
/// # Errors
/// As [`tell`].
pub fn tell_how(dir: &Path, from: &crate::outbox::Sender, text: &str) -> Result<Delivery> {
    tell_once(dir, &crate::outbox::Key::line(), from, text)
}

/// [`tell_how`] under `key`: a key already delivered is not typed again.
///
/// # Errors
/// As [`tell`].
pub fn tell_once(
    dir: &Path,
    key: &crate::outbox::Key,
    from: &crate::outbox::Sender,
    text: &str,
) -> Result<Delivery> {
    let home = Home::from_env()?;
    let rex = RexCli::from_env();
    let delivery = tell_key(&home, &rex, dir, key, from, text)?;
    if delivery == Delivery::Queued {
        crate::flush::soon(&home, &task_id(&project_name(&home, dir)?)?);
    }
    Ok(delivery)
}

/// [`tell_once`] in `home` through `rex`.
///
/// # Errors
/// As [`tell`].
pub fn tell_key(
    home: &Home,
    rex: &RexCli,
    dir: &Path,
    key: &crate::outbox::Key,
    from: &crate::outbox::Sender,
    text: &str,
) -> Result<Delivery> {
    let (_, name, _) = project(home, dir)?;
    let sous = Sous::new(home, &name);
    let delivery = tell_keyed(home, rex, &sous, dir, key, from, text)?;
    if delivery == Delivery::Queued {
        told(&name, crate::outbox::Told::Queued);
    }
    Ok(delivery)
}

/// Tells `sous`, whose checkout is `dir`, the line `text` under `key`
/// through its outbox; a closed one is reopened with the line in its
/// opening message.
///
/// # Errors
/// As [`tell`].
pub fn tell_keyed(
    home: &Home,
    rex: &RexCli,
    sous: &Sous<'_>,
    dir: &Path,
    key: &crate::outbox::Key,
    from: &crate::outbox::Sender,
    text: &str,
) -> Result<Delivery> {
    from.check(key)?;
    if sous.is_off() {
        return Ok(Delivery::Off);
    }
    let name = sous.name();
    // Typed only to an agent that is there; one Rex shows gone or exited
    // is reopened with the line.
    let open = match sous.meta().and_then(|m| m.block) {
        Some(b) => agent_open(rex, home, Some(&b), name),
        None => false,
    };
    let typed = |t: crate::outbox::Told| {
        if t.reached() {
            Delivery::Told
        } else {
            Delivery::Queued
        }
    };
    if open {
        return crate::outbox::tell_sous(home, rex, sous, key, from, text).map(typed);
    }
    // Checked again when typed: it waits queued, never in the opening.
    if key.checked_when_typed() {
        return queue_then_reopen(home, rex, sous, key, from, text, || {
            ensure_by(dir, None, false, Trigger::Auto(Cause::PaneGone))
        });
    }
    match ensure_by(dir, Some(text), false, Trigger::Auto(Cause::PaneGone))? {
        Ensured::Off => Ok(Delivery::Off),
        Ensured::Resumed | Ensured::Fresh | Ensured::FreshNoSession => Ok(Delivery::Told),
        // Another kitchn opened it meanwhile: the line was not in its start.
        Ensured::Open | Ensured::BoardAdded | Ensured::BoardRestarted => {
            crate::outbox::tell_sous(home, rex, sous, key, from, text).map(typed)
        }
        Ensured::Capped => {
            bail!("the {name} sous-chef keeps closing: not reopened, the owner was asked")
        }
        Ensured::Busy | Ensured::Waiting => {
            bail!("another kitchn is starting the {name} sous-chef: try again in a moment")
        }
    }
}

/// Queues `text` for the closed `sous`, then has `reopen` open it: the line
/// waits in the outbox whatever comes of that, and is typed now only when
/// the sous-chef was open after all.
fn queue_then_reopen(
    home: &Home,
    rex: &RexCli,
    sous: &Sous<'_>,
    key: &crate::outbox::Key,
    from: &crate::outbox::Sender,
    text: &str,
    reopen: impl FnOnce() -> Result<Ensured>,
) -> Result<Delivery> {
    crate::outbox::queue(home, sous, key, from, text)?;
    let name = sous.name();
    match reopen()? {
        // Turned off since it was looked at: the line is kept until it is on.
        Ensured::Off | Ensured::Resumed | Ensured::Fresh | Ensured::FreshNoSession => {
            Ok(Delivery::Queued)
        }
        Ensured::Open | Ensured::BoardAdded | Ensured::BoardRestarted => {
            crate::outbox::drain(home, rex, sous)?;
            Ok(if crate::outbox::waiting(sous, key) {
                Delivery::Queued
            } else {
                Delivery::Told
            })
        }
        Ensured::Capped => {
            bail!("the {name} sous-chef keeps closing: not reopened, the owner was asked")
        }
        Ensured::Busy | Ensured::Waiting => {
            bail!("another kitchn is starting the {name} sous-chef: try again in a moment")
        }
    }
}

/// The name kitchn knows the project holding `dir` by.
///
/// # Errors
/// When `dir` is in no project.
pub fn project_name(home: &Home, dir: &Path) -> Result<String> {
    project(home, dir).map(|(_, name, _)| name)
}

/// Puts `text` under `key` in the outbox of `dir`'s sous-chef without
/// typing it; [`deliver_queued`] types it. False when the sous-chef is off:
/// nothing was queued.
///
/// # Errors
/// When the project or the outbox cannot be read or written.
pub fn queue(
    dir: &Path,
    key: &crate::outbox::Key,
    from: &crate::outbox::Sender,
    text: &str,
) -> Result<bool> {
    let home = Home::from_env()?;
    let (_, name, _) = project(&home, dir)?;
    let sous = Sous::new(&home, &name);
    if sous.is_off() {
        return Ok(false);
    }
    crate::outbox::queue(&home, &sous, key, from, text)?;
    Ok(true)
}

/// Delivers what waits in the outbox of `dir`'s sous-chef: now when it is
/// open, else it is reopened, with no opening line of ours, and the next
/// drain types what waits.
///
/// # Errors
/// As [`tell`].
pub fn deliver_queued(dir: &Path) -> Result<()> {
    let home = Home::from_env()?;
    let rex = RexCli::from_env();
    let (_, name, _) = project(&home, dir)?;
    let sous = Sous::new(&home, &name);
    let open = match sous.meta().and_then(|m| m.block) {
        Some(b) => agent_open(&rex, &home, Some(&b), &name),
        None => false,
    };
    if open {
        return crate::outbox::drain(&home, &rex, &sous).map(drop);
    }
    match ensure_by(dir, None, false, Trigger::Auto(Cause::PaneGone))? {
        Ensured::Off | Ensured::Resumed | Ensured::Fresh | Ensured::FreshNoSession => Ok(()),
        Ensured::Open | Ensured::BoardAdded | Ensured::BoardRestarted => {
            crate::outbox::drain(&home, &rex, &sous).map(drop)
        }
        Ensured::Capped => {
            bail!("the {name} sous-chef keeps closing: not reopened, the owner was asked")
        }
        Ensured::Busy | Ensured::Waiting => {
            bail!("another kitchn is starting the {name} sous-chef")
        }
    }
}

/// Says when a line waits in the outbox rather than being typed now.
fn told(name: &str, told: crate::outbox::Told) {
    if !told.reached() {
        crate::util::say(&format!(
            "kitchn: the {name} sous-chef cannot take it now; it is typed once it can"
        ));
    }
}

/// Turns it off (closing its tab) or back on.
pub fn switch(dir: &Path, on: bool) -> Result<()> {
    let home = Home::from_env()?;
    let rex = RexCli::from_env();
    let (_, name, _) = project(&home, dir)?;
    let sous = Sous::new(&home, &name);
    let off = sous.dir().join("off");
    if on {
        let _ = fs::remove_file(&off);
        ensure(dir, None, false).map(drop)
    } else {
        turn_off(&rex, &home, &sous)?;
        say(&format!("The {name} sous-chef is off"));
        Ok(())
    }
}

/// Marks it off and closes its panes, holding the lock a start holds: a
/// start in progress finishes first, and its panes are the ones closed.
fn turn_off(rex: &RexCli, home: &Home, sous: &Sous<'_>) -> Result<()> {
    let _lock = SousLock::for_trigger(&sous.dir(), Trigger::Owner)?;
    kitchn_core::private::write(sous.dir().join("off"), "").context("turning it off")?;
    let Some(m) = sous.meta() else {
        return Ok(());
    };
    // Closed only when its own program says it runs there now.
    let agent = board_keep::agent(rex, home, sous.name(), m.block.as_ref());
    let board = board_keep::board(
        rex,
        home,
        sous.name(),
        m.board_block.as_ref(),
        m.board_nonce.as_deref(),
        unix_now(),
    );
    for (what, block, state) in [
        ("sous-chef", &m.block, agent),
        ("board", &m.board_block, board),
    ] {
        let Some(b) = block else { continue };
        match state {
            Running::Ours => {
                rex.close_block(b)?;
            }
            Running::Missing => {}
            Running::Idle { .. } | Running::Unidentified | Running::Unknown => say(&format!(
                "Left the {what} pane {} open: it shows {state}, not kitchn's {what}",
                b.as_str()
            )),
        }
    }
    Ok(())
}

/// The account a sous-chef of `project` on `repo` starts with: the one the
/// project names, for work that may be on GitHub.
fn account_of(home: &Home, project: &str, repo: &str) -> Result<Option<String>> {
    let hosted =
        repo.starts_with(crate::workspace::PREFIX) || crate::github_status::on_github(repo);
    let named = kitchn_core::Config::load(home)?
        .for_project(project)
        .gh_user;
    Ok(named.filter(|_| hosted))
}

/// Has the record of `project`'s sous-chef, when it has one, name the
/// account the owner just chose for the project: its next start uses it.
///
/// # Errors
/// When the settings cannot be read, or the record read or saved.
pub fn name_account(home: &Home, project: &str) -> Result<()> {
    let sous = Sous::new(home, project);
    if sous.meta().is_none() {
        return Ok(());
    }
    let Some(_lock) = SousLock::take(&sous.dir(), ACCOUNT_WAIT)? else {
        bail!(
            "another kitchn works on the {project} sous-chef: its account is as before; choose it again"
        );
    };
    let Some(mut meta) = sous.meta() else {
        return Ok(());
    };
    let account = account_of(home, project, &meta.repo)?;
    if meta.github_account != account {
        meta.github_account = account;
        sous.save(&meta)?;
    }
    Ok(())
}

/// [`name_account`] for every project with a sous-chef: after a change of the
/// account of projects that name no other.
///
/// # Errors
/// As [`name_account`]'s.
pub fn name_accounts(home: &Home) -> Result<()> {
    for project in names(home)? {
        name_account(home, &project)?;
    }
    Ok(())
}

/// How long [`name_account`] waits for a start under way.
const ACCOUNT_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// Every sous-chef's name with the account its record names.
///
/// # Errors
/// When the records cannot be listed.
pub fn accounts_recorded(home: &Home) -> Result<Vec<(String, String)>> {
    let mut all = Vec::new();
    for name in names(home)? {
        if let Some(login) = Sous::new(home, &name)
            .meta_checked()?
            .and_then(|m| m.github_account)
        {
            all.push((name, login));
        }
    }
    Ok(all)
}

/// The projects with a sous-chef's folder.
fn names(home: &Home) -> Result<Vec<String>> {
    let dirs = match fs::read_dir(home.root().join("sous")) {
        Ok(dirs) => dirs,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).context("listing the sous-chefs"),
    };
    let mut all = Vec::new();
    for dir in dirs {
        if let Ok(name) = dir?.file_name().into_string() {
            all.push(name);
        }
    }
    all.sort_unstable();
    Ok(all)
}

/// Every sous-chef, as JSON with `alive` and `off`.
pub fn list() -> Result<()> {
    let home = Home::from_env()?;
    let rex = RexCli::from_env();
    let mut all = Vec::new();
    if let Ok(dirs) = fs::read_dir(home.root().join("sous")) {
        let mut names: Vec<String> = dirs
            .filter_map(std::result::Result::ok)
            .filter_map(|d| d.file_name().to_str().map(str::to_owned))
            .collect();
        names.sort();
        for n in names {
            let sous = Sous::new(&home, &n);
            let Some(m) = sous.meta() else { continue };
            let mut v = serde_json::to_value(&m)?;
            if let Some(o) = v.as_object_mut() {
                let now = unix_now();
                let agent = board_keep::agent(&rex, &home, &n, m.block.as_ref());
                let board = board_keep::board(
                    &rex,
                    &home,
                    &n,
                    m.board_block.as_ref(),
                    m.board_nonce.as_deref(),
                    now,
                );
                // true, false, or null when kitchn cannot tell.
                o.insert("alive".into(), agent.alive().into());
                o.insert("pane".into(), agent.to_string().into());
                o.insert("board".into(), board.to_string().into());
                o.insert("off".into(), sous.is_off().into());
            }
            all.push(v);
        }
    }
    println!("{}", serde_json::to_string_pretty(&all)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_git_only_or_older_record_finds_its_host_again() {
        let found = crate::remote_host::Detected {
            named: "acmegh".into(),
            host: "github.com".into(),
            git_only: None,
        };
        let meta = |repo: &str, detected: Option<&crate::remote_host::Detected>| SousMeta {
            repo: repo.into(),
            detected: detected.cloned(),
            ..SousMeta::default()
        };
        assert!(meta("local/shop", Some(&found)).host_stale());
        assert!(meta("acme/shop", None).host_stale(), "none recorded yet");
        assert!(meta("", None).host_stale());
        assert!(!meta("acme/shop", Some(&found)).host_stale());
        let workspace = format!("{}acme", crate::workspace::PREFIX);
        assert!(!meta(&workspace, None).host_stale());
        // A record the owner's house holds without it is found again.
        let old: SousMeta = serde_json::from_str(
            r#"{"name":"shop","root":"/src/shop","repo":"local/shop","uuid":"u"}"#,
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(old.detected.is_none() && old.host_stale());
    }

    /// Tells a closed sous-chef that a run failed, `reopen` standing for the
    /// reopening; what became of the line, and whether it still waits.
    fn told_while_reopening(
        dir: &Path,
        reopen: impl FnOnce(&Sous<'_>) -> Result<Ensured>,
    ) -> (Result<Delivery>, bool) {
        use crate::outbox::{Key, Sender, Source};
        let home = Home::new(dir.join("home"));
        fs::create_dir_all(home.root()).unwrap_or_else(|e| unreachable!("{e}"));
        let rex = crate::test_rex::script(dir, "");
        let sous = Sous::new(&home, "shop");
        sous.save(&SousMeta {
            name: "shop".into(),
            ..SousMeta::default()
        })
        .unwrap_or_else(|e| unreachable!("{e:#}"));
        let task = TaskId::new("shop-i7-inspect-1").unwrap_or_else(|e| unreachable!("{e}"));
        let key = Key::run_failed(&task, "run#1").unwrap_or_else(|e| unreachable!("{e:#}"));
        let from = Sender::Kitchn(Source::Run);
        let told = queue_then_reopen(&home, &rex, &sous, &key, &from, "it failed", || {
            // Queued before anything opens.
            assert!(crate::outbox::waiting(&sous, &key));
            reopen(&sous)
        });
        (told, crate::outbox::waiting(&sous, &key))
    }

    #[test]
    fn a_line_queued_for_a_sous_chef_turned_off_meanwhile_is_said_queued() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (told, waits) = told_while_reopening(tmp.path(), |sous| {
            assert!(!sous.is_off(), "on when it was looked at");
            fs::write(sous.dir().join("off"), "")?;
            assert!(sous.is_off());
            Ok(Ensured::Off)
        });
        assert_eq!(told.ok(), Some(Delivery::Queued));
        assert!(waits, "kept until it is on again");
    }

    #[test]
    fn a_line_queued_for_a_closed_sous_chef_waits_whatever_its_reopening_does() {
        for ensured in [Ensured::Resumed, Ensured::Fresh, Ensured::FreshNoSession] {
            let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
            let (told, waits) = told_while_reopening(tmp.path(), |_| Ok(ensured));
            assert_eq!(told.ok(), Some(Delivery::Queued));
            assert!(waits);
        }
        for ensured in [Ensured::Busy, Ensured::Waiting, Ensured::Capped] {
            let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
            let (told, waits) = told_while_reopening(tmp.path(), |_| Ok(ensured));
            assert!(told.is_err());
            assert!(waits, "said as an error, and still kept");
        }
    }

    #[test]
    fn only_the_kitchn_process_of_a_source_sends_its_notice() {
        use crate::outbox::Source;
        assert!(notice_caller(Source::Watcher, None, Some("watcher")).is_ok());
        assert!(notice_caller(Source::Watcher, Some(""), Some("watcher")).is_ok());
        let refused = |r: Result<()>| r.err().map_or_default(|e| e.to_string());
        // A task, even with the marker.
        assert!(
            refused(notice_caller(
                Source::Watcher,
                Some("shop-i7"),
                Some("watcher")
            ))
            .contains("task shop-i7 cannot speak as kitchn")
        );
        // No marker, another source's, or junk.
        for caller in [None, Some(""), Some("heartbeat"), Some("owner")] {
            assert!(
                refused(notice_caller(Source::Watcher, None, caller))
                    .contains("only kitchn's watcher sends its notices"),
                "{caller:?}"
            );
        }
    }

    #[test]
    fn an_even_split_misses_an_eighty_share() {
        assert!(share_holds(0.8, 80));
        assert!(share_holds(0.71, 80) && share_holds(0.89, 80));
        assert!(!share_holds(0.69, 80) && !share_holds(0.91, 80));
        assert!(!share_holds(0.5, 80));
        assert!(share_holds(0.5, 50));
    }

    #[test]
    fn starts_are_limited_in_the_window() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let sous = Sous::new(&home, "eu");
        fs::create_dir_all(sous.dir()).unwrap_or_else(|e| unreachable!("{e}"));
        for t in [1_000, 1_100, 1_200] {
            sous.note_start(t, false)
                .unwrap_or_else(|e| unreachable!("{e}"));
        }
        assert!(sous.note_start(1_300, false).is_err());
        assert!(
            sous.note_start(1_300, true).is_ok(),
            "--force allows one start"
        );
        assert!(sous.capped(1_301), "and keeps the history");
        assert!(sous.note_start(1_301, false).is_err());
    }

    #[test]
    fn old_starts_fall_out_of_the_window() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let sous = Sous::new(&home, "eu");
        fs::create_dir_all(sous.dir()).unwrap_or_else(|e| unreachable!("{e}"));
        for t in [1_000, 1_100, 1_200] {
            sous.note_start(t, false)
                .unwrap_or_else(|e| unreachable!("{e}"));
        }
        assert!(sous.note_start(1_000 + START_WINDOW + 1, false).is_ok());
    }

    fn r() -> &'static Path {
        Path::new("/r/eu")
    }

    fn never(_: &str) -> bool {
        false
    }

    fn not_found(_: &CodexSous) -> Option<String> {
        None
    }

    #[test]
    fn a_claude_sous_chef_resumes_the_session_it_was_given() {
        let mut meta = SousMeta::default();
        let fresh = opening(
            &mut meta,
            Agent::Claude,
            r(),
            "sous-chef · eu",
            5,
            never,
            not_found,
        );
        assert!(!fresh.resumes);
        assert_eq!(
            fresh.args,
            [
                "--session-id",
                meta.uuid.as_str(),
                "--name",
                "sous-chef · eu"
            ]
        );
        let uuid = meta.uuid.clone();
        let again = opening(
            &mut meta,
            Agent::Claude,
            r(),
            "x",
            9,
            |u| u == uuid,
            not_found,
        );
        assert_eq!(again.args, ["--resume", uuid.as_str()]);
        assert!(again.resumes && meta.codex.is_none());
    }

    #[test]
    fn a_codex_sous_chef_is_tagged_then_resumed_by_the_session_found() {
        let mut meta = SousMeta::default();
        let fresh = opening(&mut meta, Agent::Codex, r(), "x", 100, never, not_found);
        assert_eq!(
            fresh,
            Opening {
                args: Vec::new(),
                resumes: false
            }
        );
        let tag = meta.codex.as_ref().map(|c| (c.tag.clone(), c.since));
        assert!(
            tag.as_ref()
                .is_some_and(|(t, s)| t.starts_with("kitchn-sous ") && *s == 100)
        );
        assert_eq!(meta.agent, Some(Agent::Codex));
        let id = "01a288c0-9a5f-7230-a261-ac4276efc766";
        let wanted = tag.map_or_default(|(t, _)| t);
        let resumed = opening(&mut meta, Agent::Codex, r(), "x", 200, never, |c| {
            (c.tag == wanted).then(|| id.to_owned())
        });
        assert_eq!(resumed.args, ["resume", id]);
        assert_eq!(meta.codex.as_ref().and_then(|c| c.id.as_deref()), Some(id));
    }

    #[test]
    fn a_codex_session_not_found_starts_fresh_with_a_new_tag() {
        let mut meta = SousMeta::default();
        opening(&mut meta, Agent::Codex, r(), "x", 100, never, not_found);
        let first = meta.codex.clone();
        let again = opening(&mut meta, Agent::Codex, r(), "x", 300, never, not_found);
        assert!(!again.resumes);
        assert_ne!(meta.codex, first);
        assert_eq!(meta.codex.as_ref().map(|c| c.since), Some(300));
    }

    /// A Codex rollout of session `id` in `cwd` whose first message holds `tag`.
    fn codex_rollout(id: &str, cwd: &str, tag: &str) -> String {
        let meta = serde_json::json!({ "type": "session_meta",
            "payload": { "id": id, "cwd": cwd, "source": "cli" } });
        let first = serde_json::json!({ "type": "event_msg",
            "payload": { "type": "item_completed",
                "item": { "type": "UserMessage",
                    "content": [{ "type": "text", "text": format!("brief ({tag})") }] } } });
        format!("{meta}\n{first}\n")
    }

    #[test]
    fn another_checkout_with_the_same_name_starts_fresh() {
        let one = Path::new("/one/app");
        let two = Path::new("/two/app");
        let mut meta = SousMeta {
            root: one.into(),
            uuid: "u1".into(),
            ..SousMeta::default()
        };
        let claude = opening(&mut meta, Agent::Claude, two, "x", 1, |_| true, not_found);
        assert_eq!(claude.args.first().map(String::as_str), Some("--resume"));
        assert_ne!(meta.uuid, "u1", "not /one/app's Claude session");
        let same = SousMeta {
            root: one.into(),
            uuid: "u1".into(),
            ..SousMeta::default()
        };
        let mut again = same.clone();
        let open = opening(
            &mut again,
            Agent::Claude,
            one,
            "x",
            1,
            |u| u == "u1",
            not_found,
        );
        assert_eq!(open.args, ["--resume", "u1"], "its own checkout resumes");

        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let id = "01a288c0-9a5f-7230-a261-ac4276efc766";
        let day = tmp.path().join("2026/12/18");
        fs::create_dir_all(&day).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(
            day.join(format!("rollout-2026-12-18T05-44-14-{id}.jsonl")),
            codex_rollout(id, "/one/app", "kitchn-sous t"),
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        let codex = CodexSous {
            tag: "kitchn-sous t".into(),
            since: 1,
            id: Some(id.into()),
        };
        assert_eq!(codex.session(tmp.path(), one).as_deref(), Some(id));
        assert_eq!(
            codex.session(tmp.path(), two),
            None,
            "the recorded rollout is /one/app's"
        );
        let mut meta = SousMeta {
            root: one.into(),
            agent: Some(Agent::Codex),
            codex: Some(codex),
            ..SousMeta::default()
        };
        let open = opening(&mut meta, Agent::Codex, two, "x", 5, never, |c| {
            c.session(tmp.path(), two)
        });
        assert!(!open.resumes);
        assert_eq!(
            meta.codex.as_ref().map(|c| (c.id.is_none(), c.since)),
            Some((true, 5))
        );
    }

    #[test]
    fn the_other_checkouts_record_is_kept() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let sous = Sous::new(&home, "app");
        fs::create_dir_all(sous.dir()).unwrap_or_else(|e| unreachable!("{e}"));
        let one = SousMeta {
            name: "app".into(),
            root: "/one/app".into(),
            uuid: "u1".into(),
            ..SousMeta::default()
        };
        sous.keep_other(&one)
            .unwrap_or_else(|e| unreachable!("{e}"));
        let kept: Vec<String> = fs::read_dir(sous.dir()).map_or_default(|d| {
            d.filter_map(std::result::Result::ok)
                .map(|e| fs::read_to_string(e.path()).unwrap_or_default())
                .collect()
        });
        assert_eq!(kept.len(), 1);
        assert!(
            kept.iter()
                .all(|t| t.contains("/one/app") && t.contains("u1"))
        );
        assert!(!other_checkout(&one, Path::new("/one/app")));
        assert!(other_checkout(&one, Path::new("/two/app")));
        assert!(!other_checkout(&SousMeta::default(), Path::new("/two/app")));
    }

    #[test]
    fn an_out_of_range_start_time_starts_fresh() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let c = CodexSous {
            tag: "kitchn-sous t".into(),
            since: u64::MAX,
            id: None,
        };
        assert_eq!(c.session(tmp.path(), r()), None);
        let mut meta = SousMeta {
            agent: Some(Agent::Codex),
            codex: Some(c),
            ..SousMeta::default()
        };
        let open = opening(&mut meta, Agent::Codex, r(), "x", 7, never, |c| {
            c.session(tmp.path(), r())
        });
        assert!(!open.resumes);
        assert_eq!(meta.codex.as_ref().map(|c| c.since), Some(7));
    }

    #[test]
    fn a_deleted_codex_session_is_not_resumed() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let id = "01a288c0-9a5f-7230-a261-ac4276efc766";
        let day = tmp.path().join("2026/12/18");
        fs::create_dir_all(&day).unwrap_or_else(|e| unreachable!("{e}"));
        let rollout = day.join(format!("rollout-2026-12-18T05-44-14-{id}.jsonl"));
        fs::write(&rollout, codex_rollout(id, "/r/eu", "kitchn-sous t"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let mut meta = SousMeta {
            agent: Some(Agent::Codex),
            codex: Some(CodexSous {
                tag: "kitchn-sous t".into(),
                since: 1,
                id: Some(id.into()),
            }),
            ..SousMeta::default()
        };
        let root = Path::new("/r/eu");
        let found = |c: &CodexSous| c.session(tmp.path(), root);
        assert_eq!(
            opening(&mut meta, Agent::Codex, r(), "x", 2, never, found).args,
            ["resume", id]
        );
        fs::remove_file(&rollout).unwrap_or_else(|e| unreachable!("{e}"));
        let after = opening(&mut meta, Agent::Codex, r(), "x", 3, never, found);
        assert!(!after.resumes, "a deleted session starts fresh");
        assert_eq!(
            meta.codex.as_ref().map(|c| (c.id.is_none(), c.since)),
            Some((true, 3))
        );
    }

    #[test]
    fn switching_agents_drops_the_other_session() {
        let mut meta = SousMeta {
            uuid: "c1".into(),
            ..SousMeta::default()
        };
        let codex = opening(&mut meta, Agent::Codex, r(), "x", 1, |_| true, not_found);
        assert!(
            !codex.resumes && meta.uuid.is_empty(),
            "the Claude id is not resumed by Codex"
        );
        let claude = opening(
            &mut meta,
            Agent::Claude,
            r(),
            "x",
            2,
            |_| true,
            |_| Some("01a288c0-9a5f-7230-a261-ac4276efc766".into()),
        );
        assert!(meta.codex.is_none());
        assert_eq!(claude.args.first().map(String::as_str), Some("--resume"));
        assert_ne!(meta.uuid, "c1");
    }

    #[test]
    fn an_old_record_without_an_agent_is_claude() {
        let m: SousMeta =
            serde_json::from_str(r#"{"name":"eu","root":"/r/eu","repo":"o/eu","uuid":"u"}"#)
                .unwrap_or_else(|e| unreachable!("{e}"));
        let mut m = m;
        let open = opening(&mut m, Agent::Claude, r(), "x", 1, |u| u == "u", not_found);
        assert_eq!(open.args, ["--resume", "u"]);
    }

    #[test]
    fn a_session_is_its_own_only_on_the_same_agent_and_checkout() {
        let claude = SousMeta {
            root: r().into(),
            uuid: "u".into(),
            ..SousMeta::default()
        };
        assert!(has_own_session(&claude, r(), Agent::Claude));
        assert!(!has_own_session(&claude, r(), Agent::Codex));
        assert!(!has_own_session(
            &claude,
            Path::new("/other/eu"),
            Agent::Claude
        ));
        assert!(
            !has_own_session(&SousMeta::default(), r(), Agent::Claude),
            "never started"
        );
        let codex = SousMeta {
            agent: Some(Agent::Codex),
            codex: Some(CodexSous {
                tag: "t".into(),
                since: 1,
                id: None,
            }),
            ..SousMeta::default()
        };
        assert!(has_own_session(&codex, r(), Agent::Codex));
    }

    #[test]
    fn a_session_that_cannot_be_resumed_is_said_in_the_journal() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let sous = Sous::new(&home, "eu");
        fs::create_dir_all(sous.dir()).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(sous.journal(), "# Sous-chef journal: o/eu\n")
            .unwrap_or_else(|e| unreachable!("{e}"));
        let sweep = Trigger::Auto(Cause::Sweep);
        let journal = || fs::read_to_string(sous.journal()).unwrap_or_default();
        assert_eq!(
            started(&sous, true, true, sweep).ok(),
            Some(Ensured::Resumed)
        );
        assert_eq!(
            started(&sous, false, false, sweep).ok(),
            Some(Ensured::Fresh)
        );
        assert_eq!(journal(), "# Sous-chef journal: o/eu\n", "nothing to say");
        assert_eq!(
            started(&sous, false, true, sweep).ok(),
            Some(Ensured::FreshNoSession)
        );
        let text = journal();
        assert!(text.starts_with("# Sous-chef journal: o/eu\n\n- "));
        assert!(text.contains(
            "kitchn could not resume your earlier session (reopened by the keep-alive sweep); you started fresh from your brief."
        ));
    }

    #[test]
    fn keep_alive_past_the_cap_raises_the_notice_and_the_owner_is_refused() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let sous = Sous::new(&home, "eu");
        let sweep = Trigger::Auto(Cause::Sweep);
        for t in [1_000, 1_100, 1_200] {
            assert!(admit(&home, &sous, t, false, sweep).unwrap_or(false));
        }
        assert!(!admit(&home, &sous, 1_300, false, sweep).unwrap_or(true));
        assert!(!admit(&home, &sous, 1_310, false, sweep).unwrap_or(true));
        let id = keepalive::task_id("eu").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(kitchn_core::questions(&home, &id).len(), 1, "one notice");
        assert!(admit(&home, &sous, 1_320, false, Trigger::Owner).is_err());
        assert!(
            admit(&home, &sous, 1_330, true, Trigger::Answer).unwrap_or(false),
            "the answer forces one start"
        );
        let qs = || kitchn_core::questions(&home, &id);
        kitchn_core::answer_open_questions(
            &home,
            &id,
            kitchn_core::Pick::One(1),
            "reopen it",
            "owner",
            "t",
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(
            !admit(&home, &sous, 1_340, false, sweep).unwrap_or(true),
            "the next close inside the window is not reopened"
        );
        assert_eq!(qs().len(), 2, "the notice is raised again");
        assert!(qs().last().is_some_and(kitchn_core::Question::is_open));
        assert!(
            admit(&home, &sous, 1_330 + START_WINDOW, false, sweep).unwrap_or(false),
            "the window passed"
        );
    }

    #[test]
    fn task_ids_are_made_from_any_project_name() {
        let id = |n: &str| task_id(n).map(|t| t.as_str().to_owned()).ok();
        assert_eq!(id("eu-fstp").as_deref(), Some("eu-fstp-sous"));
        assert_eq!(id("Demo App").as_deref(), Some("demo-app-sous"));
        assert_eq!(id(".hidden").as_deref(), Some("hidden-sous"));
        assert_eq!(id("").as_deref(), Some("-sous"));
    }

    #[test]
    fn a_sous_chefs_task_finds_its_record_by_the_sanitized_id() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let sous = Sous::new(&home, "Demo");
        sous.save(&SousMeta {
            name: "Demo".into(),
            ..SousMeta::default()
        })
        .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            of_task(&home, "demo-sous").map(|m| m.name).as_deref(),
            Some("Demo")
        );
        assert!(of_task(&home, "other-sous").is_none());
        assert!(of_task(&home, "demo").is_none(), "not a sous-chef's id");
    }

    #[test]
    fn only_a_transcript_with_content_is_resumed() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let dir = tmp.path().join("-r-eu");
        fs::create_dir_all(&dir).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(!session_in(tmp.path(), "u1"), "none");
        fs::write(dir.join("u1.jsonl"), "").unwrap_or_else(|e| unreachable!("{e}"));
        assert!(!session_in(tmp.path(), "u1"), "empty");
        fs::write(dir.join("u1.jsonl"), "{}\n").unwrap_or_else(|e| unreachable!("{e}"));
        assert!(session_in(tmp.path(), "u1"));
        fs::create_dir_all(dir.join("u2.jsonl")).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(!session_in(tmp.path(), "u2"), "not a file");
        assert!(!session_in(&tmp.path().join("missing"), "u1"));
    }

    /// A record of a start that wrote no pane, `age` seconds before `NOW`.
    fn unfinished(age: u64) -> SousMeta {
        SousMeta {
            name: "eu".into(),
            starting: Some(kitchn_core::utc_from_unix(NOW - age)),
            ..SousMeta::default()
        }
    }

    const NOW: u64 = 1_800_000_000;

    /// A Rex whose session `eu` holds panes in tabs labelled `labels`.
    fn session_with(dir: &Path, labels: &[&str]) -> RexCli {
        let blocks: Vec<String> = (0..labels.len())
            .map(|n| format!(r#"{{"block_id":"block:{n}","label":"","window_id":"window:{n}"}}"#))
            .collect();
        let windows: Vec<String> = labels
            .iter()
            .enumerate()
            .map(|(n, l)| format!(r#"{{"window_id":"window:{n}","label":"{l}"}}"#))
            .collect();
        crate::test_rex::script(
            dir,
            &format!(
                "  'session ls'*) echo '{{\"sessions\":[{{\"label\":\"eu\",\"session_id\":\"s1\"}}]}}'; exit 0 ;;\n  'block ls'*) echo '{{\"blocks\":[{}]}}'; exit 0 ;;\n  'window ls'*) echo '{{\"windows\":[{}]}}'; exit 0 ;;",
                blocks.join(","),
                windows.join(",")
            ),
        )
    }

    fn pending(rex: &RexCli, meta: &SousMeta, trigger: Trigger) -> Result<Pending> {
        pending_start(rex, meta, trigger, NOW)
    }

    #[test]
    fn keep_alive_waits_for_a_young_start_without_a_pane() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let rex = session_with(tmp.path(), &["sous-chef · eu"]);
        let sweep = Trigger::Auto(Cause::Sweep);
        assert_eq!(
            pending(&rex, &unfinished(30), sweep).ok(),
            Some(Pending::Wait)
        );
        assert_eq!(
            pending(
                &rex,
                &unfinished(START_GRACE_SECS - 1),
                Trigger::Auto(Cause::RexEvent)
            )
            .ok(),
            Some(Pending::Wait)
        );
        assert_eq!(
            crate::test_rex::calls(tmp.path()),
            "",
            "no rex call while it waits"
        );
        // The owner does not wait: the pane is looked for at once.
        let adopted = pending(&rex, &unfinished(30), Trigger::Owner).ok();
        assert!(matches!(adopted, Some(Pending::Adopt(p)) if p.block.as_str() == "block:0"));
    }

    #[test]
    fn a_start_on_a_server_that_does_not_read_is_never_taken_for_none() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        // This server has no session for the project: without the check, a
        // second sous-chef would start.
        let rex = crate::test_rex::script(
            tmp.path(),
            "  *'session ls'*) echo '{\"sessions\":[]}'; exit 0 ;;",
        );
        let on = |server: &str| SousMeta {
            starting_on: Some(server.into()),
            ..unfinished(START_GRACE_SECS)
        };
        for trigger in [Trigger::Owner, Trigger::Auto(Cause::Sweep)] {
            let said = pending(&rex, &on("-bad"), trigger).map_err(|e| format!("{e:#}"));
            assert!(
                said.as_ref()
                    .is_err_and(|e| e.contains("no other is started")
                        && e.contains("starting_on")
                        && e.contains("-bad")),
                "{said:?}"
            );
        }
        assert_eq!(crate::test_rex::calls(tmp.path()), "", "no server is asked");
        let good = pending(&rex, &on("unix:///s"), Trigger::Owner);
        assert_eq!(good.ok(), Some(Pending::None));
    }

    #[test]
    fn past_the_grace_the_labelled_pane_is_adopted_before_opening_one() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let rex = session_with(tmp.path(), &["cook: x", "sous-chef · eu"]);
        let found = pending(
            &rex,
            &unfinished(START_GRACE_SECS),
            Trigger::Auto(Cause::Sweep),
        );
        assert!(
            matches!(&found, Ok(Pending::Adopt(p)) if p.block.as_str() == "block:1" && p.window == "window:1"),
            "{found:?}"
        );
        // An unreadable start time counts as old.
        let odd = SousMeta {
            starting: Some("t".into()),
            ..unfinished(0)
        };
        assert!(matches!(
            pending(&rex, &odd, Trigger::Auto(Cause::Sweep)),
            Ok(Pending::Adopt(_))
        ));
    }

    #[test]
    fn with_no_labelled_pane_or_no_unfinished_start_one_opens() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let rex = session_with(tmp.path(), &["cook: x", "sous-chef · other"]);
        let sweep = Trigger::Auto(Cause::Sweep);
        assert_eq!(
            pending(&rex, &unfinished(600), sweep).ok(),
            Some(Pending::None)
        );
        // A recorded pane that is gone, or no start under way: no search.
        let gone = SousMeta {
            block: BlockId::new("block:9").ok(),
            ..unfinished(600)
        };
        let calls = crate::test_rex::calls(tmp.path()).lines().count();
        assert_eq!(pending(&rex, &gone, sweep).ok(), Some(Pending::None));
        let settled = SousMeta {
            starting: None,
            ..unfinished(600)
        };
        assert_eq!(pending(&rex, &settled, sweep).ok(), Some(Pending::None));
        assert_eq!(crate::test_rex::calls(tmp.path()).lines().count(), calls);
        // No session for the project: nothing of it can be open.
        let empty = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let none = crate::test_rex::script(
            empty.path(),
            "  'session ls'*) echo '{\"sessions\":[]}'; exit 0 ;;",
        );
        assert_eq!(
            pending(&none, &unfinished(600), sweep).ok(),
            Some(Pending::None)
        );
    }

    #[test]
    fn several_labelled_panes_or_an_unlistable_session_open_nothing() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let rex = session_with(tmp.path(), &["sous-chef · eu", "sous-chef · eu"]);
        let sweep = Trigger::Auto(Cause::Sweep);
        let two = pending(&rex, &unfinished(600), sweep)
            .err()
            .map(|e| e.to_string());
        assert!(two.is_some_and(|e| e.starts_with("2 panes are labelled")));
        let down = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let unlisted = crate::test_rex::script(
            down.path(),
            "  'session ls'*) echo '{\"sessions\":[{\"label\":\"eu\",\"session_id\":\"s1\"}]}'; exit 0 ;;",
        );
        assert!(pending(&unlisted, &unfinished(600), sweep).is_err());
    }

    /// A home whose watch.pid holds `pid`, and a stand-in kitchn.
    fn watch_fixture(dir: &Path, pid: &str) -> (Home, String) {
        let home = Home::new(dir.join("home"));
        fs::create_dir_all(home.root()).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(home.root().join("watch.pid"), pid).unwrap_or_else(|e| unreachable!("{e}"));
        (home, crate::watch::test_kitchn::stand_in(dir))
    }

    fn open_sous() -> SousMeta {
        SousMeta {
            name: "eu".into(),
            block: BlockId::new("block:1").ok(),
            ..SousMeta::default()
        }
    }

    #[test]
    fn an_open_sous_chef_starts_a_watcher_whose_pid_is_dead_without_a_tab() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, exe) = watch_fixture(tmp.path(), "999999999");
        assert!(ensure_watcher(&home, &open_sous(), &exe).is_ok());
        let started = crate::watch::test_kitchn::starts(tmp.path(), 1);
        assert_eq!(started.len(), 1, "{started:?}");
        assert!(started[0].starts_with("watch "), "{started:?}");
    }

    #[test]
    fn a_running_watcher_is_left_alone() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, exe) = watch_fixture(tmp.path(), "999999999");
        let _watcher =
            crate::watch::test_kitchn::live_watcher(&home, &crate::test_rex::installed(&home));
        assert!(ensure_watcher(&home, &open_sous(), &exe).is_ok());
        assert_eq!(
            crate::watch::test_kitchn::starts(tmp.path(), 0),
            [] as [String; 0]
        );
    }

    #[test]
    fn without_a_pane_no_watcher_is_started() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, exe) = watch_fixture(tmp.path(), "999999999");
        let meta = SousMeta {
            block: None,
            ..open_sous()
        };
        assert!(ensure_watcher(&home, &meta, &exe).is_ok());
        assert_eq!(
            crate::watch::test_kitchn::starts(tmp.path(), 0),
            [] as [String; 0]
        );
    }

    #[test]
    fn a_watcher_that_cannot_start_is_an_error() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, _) = watch_fixture(tmp.path(), "999999999");
        let missing = tmp.path().join("nowhere").display().to_string();
        let err = ensure_watcher(&home, &open_sous(), &missing)
            .err()
            .map(|e| format!("{e:#}"));
        assert!(
            err.as_deref()
                .is_some_and(|e| e.starts_with("starting the watcher")),
            "{err:?}"
        );
    }

    /// What `rex session inspect` says of the tab `window:1`, with the new
    /// board block:3 at `ratio` over the agent block:1: whether it is its
    /// session's `active` one, and whether an app `owned` the board's pane.
    fn in_tab(ratio: f64, active: bool, owned: bool) -> String {
        serde_json::json!({
            "active_window_id": if active { "window:1" } else { "window:2" },
            "windows": [{ "window_id": "window:1", "layers": [{
                "layout": { "split": {
                    "ratio": ratio,
                    "before": { "block_id": "block:3" },
                    "after": { "block_id": "block:1" },
                }},
                "blocks": [
                    { "block_id": "block:1" },
                    { "block_id": "block:3", "owner": owned.then_some("client:1") },
                ],
            }]}],
        })
        .to_string()
    }

    /// `case` arms of a Rex whose new board says it runs, as a real one
    /// does: with the nonce it was launched with.
    fn board_says(home: &Home) -> String {
        let says = home.root().join("boards/eu/3.json");
        format!(
            "  split*) n=$(echo \"$*\" | sed -n 's/.*KR_BOARD_NONCE=\\([0-9a-f-]*\\).*/\\1/p'); echo \"{{\\\"block\\\":\\\"block:3\\\",\\\"nonce\\\":\\\"$n\\\",\\\"pid\\\":6,\\\"at\\\":$(date +%s)}}\" > '{}'; echo '{{\"block_ids\":[\"block:3\"]}}'; exit 0 ;;\n  *block:3*process) echo '{RUNNING}'; exit 0 ;;\n",
            says.display()
        )
    }

    /// How many of the calls the fake Rex got start with `start`.
    fn calls_of(dir: &Path, start: &str) -> usize {
        crate::test_rex::calls(dir)
            .lines()
            .filter(|l| l.starts_with(start))
            .count()
    }

    /// How often the fake Rex was asked for a pane's size.
    fn sizes_asked(dir: &Path) -> usize {
        crate::test_rex::calls(dir)
            .lines()
            .filter(|l| l.ends_with(" size"))
            .count()
    }

    /// An open `eu` sous-chef (agent block:1, board block:2 launched with
    /// nonce `n1`) whose board pane runs `board` (a `rex block call
    /// process` answer); its board says it runs as pid 6. A new
    /// split is block:3, in a tab that is not shown.
    fn board_fixture(dir: &Path, board: &str) -> (Home, SousMeta, RexCli) {
        let home = Home::new(dir.join("home"));
        let meta = SousMeta {
            name: "eu".into(),
            root: dir.join("eu"),
            window: Some("window:1".into()),
            block: BlockId::new("block:1").ok(),
            board_block: BlockId::new("block:2").ok(),
            board_nonce: Some("n1".into()),
            ..SousMeta::default()
        };
        Sous::new(&home, "eu")
            .save(&meta)
            .unwrap_or_else(|e| unreachable!("{e}"));
        // Dated ahead: it stays fresh however slowly the test goes on.
        crate::test_rex::board_said(&home, "eu", "block:2", "n1", 6, unix_now() + 3600);
        let rex = crate::test_rex::script(
            dir,
            &format!(
                "  *block:2*process) echo '{board}'; exit 0 ;;\n  'session inspect'*) echo '{}'; exit 0 ;;\n  'block ls'*) echo '{{\"blocks\":[]}}'; exit 0 ;;\n  split*) echo '{{\"block_ids\":[\"block:3\"]}}'; exit 0 ;;\n  'block close'*|send*) exit 0 ;;",
                in_tab(0.8, false, false)
            ),
        );
        (home, meta, rex)
    }

    /// `rex block call process` answers for the board pane.
    const RESTORED_SHELL: &str =
        r#"{"child":{"pid":7,"name":"login"},"foreground":{"pid":8,"name":"zsh","argv0":"-zsh"}}"#;
    const RUNNING: &str = r#"{"foreground":{"pid":6,"name":"kitchn"}}"#;
    const EXITED: &str = r#"{"last_exit":{"exit_code":1},"child":null,"foreground":null}"#;
    const EDITOR: &str = r#"{"foreground":{"pid":9,"name":"vim"}}"#;

    fn edit_rex(dir: &Path, first_arms: &str) -> RexCli {
        let script = fs::read_to_string(dir.join("rex.text"))
            .unwrap_or_else(|e| unreachable!("{e}"))
            .replacen(
                "case \"$*\" in\n",
                &format!("case \"$*\" in\n{first_arms}"),
                1,
            );
        crate::test_exe::write(&dir.join("rex"), &script);
        crate::test_rex::script_at(dir)
    }

    fn attempts(sous: &Sous<'_>) -> u32 {
        Relaunches::load(&sous.dir()).map_or(u32::MAX, |r| r.attempts)
    }

    #[test]
    fn an_idle_board_pane_is_closed_and_a_new_board_opened_with_a_new_nonce() {
        for board in [RESTORED_SHELL, EXITED] {
            let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
            let (home, mut meta, rex) = board_fixture(tmp.path(), board);
            let sous = Sous::new(&home, "eu");
            let kept = ensure_board(&rex, &home, &sous, &mut meta, BoardFor::Keep);
            assert_eq!(kept.ok(), Some(BoardKept::Added), "{board}");
            let calls = crate::test_rex::calls(tmp.path());
            assert!(calls.contains("block close -s block:2 block:2"), "{calls}");
            assert!(!calls.contains("send"), "nothing typed: {calls}");
            let split = calls
                .lines()
                .find(|l| l.starts_with("split "))
                .unwrap_or_default();
            let nonce = meta.board_nonce.clone().unwrap_or_default();
            assert!(!nonce.is_empty() && nonce != "n1");
            assert!(
                split.contains(&format!("KR_BOARD_NONCE={nonce}")),
                "{split}"
            );
            assert_eq!(meta.board_block, BlockId::new("block:3").ok());
            assert_eq!(attempts(&sous), 1, "counted");
            // At once again: the back-off holds it.
            meta.board_block = BlockId::new("block:2").ok();
            meta.board_nonce = Some("n1".into());
            fs::remove_file(tmp.path().join("calls")).unwrap_or_else(|e| unreachable!("{e}"));
            let kept = ensure_board(&rex, &home, &sous, &mut meta, BoardFor::Keep);
            assert_eq!(kept.ok(), Some(BoardKept::Kept));
            assert!(!crate::test_rex::calls(tmp.path()).contains("split"));
        }
    }

    #[test]
    fn a_running_board_is_left_alone_and_ten_steady_minutes_clear_its_count() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, mut meta, rex) = board_fixture(tmp.path(), RUNNING);
        let sous = Sous::new(&home, "eu");
        Relaunches::default()
            .after_relaunch(0)
            .save(&sous.dir())
            .unwrap_or_else(|e| unreachable!("{e}"));
        let kept = ensure_board(&rex, &home, &sous, &mut meta, BoardFor::Keep);
        assert_eq!(kept.ok(), Some(BoardKept::Kept));
        let calls = crate::test_rex::calls(tmp.path());
        assert_eq!(calls, "block call -s block:2 -b block:2 process\n");
        let seen = Relaunches::load(&sous.dir()).unwrap_or_default();
        assert_eq!(seen.attempts, 1, "seen running only now");
        Relaunches {
            healthy_since: Some(unix_now() - 600),
            ..seen
        }
        .save(&sous.dir())
        .unwrap_or_else(|e| unreachable!("{e}"));
        let kept = ensure_board(&rex, &home, &sous, &mut meta, BoardFor::Keep);
        assert_eq!(kept.ok(), Some(BoardKept::Kept));
        assert_eq!(attempts(&sous), 0);
    }

    #[test]
    fn a_running_board_whose_binary_was_replaced_is_opened_again_uncounted() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, mut meta, rex) = board_fixture(tmp.path(), RUNNING);
        let sous = Sous::new(&home, "eu");
        // As a kitchn that did not name its binary recorded it.
        let beat =
            serde_json::json!({ "block": "block:2", "nonce": "n1", "pid": 6, "at": unix_now() });
        fs::write(home.root().join("boards/eu/2.json"), beat.to_string())
            .unwrap_or_else(|e| unreachable!("{e}"));
        edit_rex(tmp.path(), &board_says(&home));
        let sweep = Trigger::Auto(Cause::Sweep);
        let kept = keep_open(&rex, &home, &sous, &mut meta, sweep);
        assert_eq!(kept.ok(), Some(Ensured::BoardRestarted));
        let calls = crate::test_rex::calls(tmp.path());
        assert!(calls.contains("block close -s block:2 block:2"), "{calls}");
        assert!(!calls.contains("send"), "nothing typed: {calls}");
        assert_eq!(meta.board_block, BlockId::new("block:3").ok());
        assert_eq!(attempts(&sous), 0, "it did not fail");
        // Its tab is not shown, so no size can come: none is asked for.
        assert_eq!(sizes_asked(tmp.path()), 0, "{calls}");
        let feed = kitchn_core::recent_activity(
            &home,
            &task_id("eu").unwrap_or_else(|e| unreachable!("{e}")),
            5,
        );
        assert!(
            feed.iter().any(|a| a
                .text
                .starts_with("its board was restarted on the installed kitchn")),
            "the feed says so"
        );
    }

    #[test]
    fn a_board_opened_again_that_never_says_it_runs_is_no_restart() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, mut meta, rex) = board_fixture(tmp.path(), RUNNING);
        let sous = Sous::new(&home, "eu");
        let old =
            serde_json::json!({ "block": "block:2", "nonce": "n1", "pid": 6, "at": unix_now() });
        fs::write(home.root().join("boards/eu/2.json"), old.to_string())
            .unwrap_or_else(|e| unreachable!("{e}"));
        let sweep = Trigger::Auto(Cause::Sweep);
        let err = keep_open(&rex, &home, &sous, &mut meta, sweep)
            .err()
            .map_or_default(|e| format!("{e:#}"));
        assert!(err.contains("did not say it runs"), "{err}");
        assert_eq!(
            meta.board_block,
            BlockId::new("block:3").ok(),
            "recorded, so the next pass looks at it"
        );
        let feed = kitchn_core::recent_activity(
            &home,
            &task_id("eu").unwrap_or_else(|e| unreachable!("{e}")),
            5,
        );
        assert!(
            !feed.iter().any(|a| a.text.contains("was restarted")),
            "never reported as restarted"
        );
    }

    #[test]
    fn a_board_that_keeps_failing_is_told_to_the_sous_chef_once() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, mut meta, rex) = board_fixture(tmp.path(), RESTORED_SHELL);
        let sous = Sous::new(&home, "eu");
        let outbox = sous.dir().join("outbox");
        let queued = || fs::read_dir(&outbox).map_or(0, Iterator::count);
        let again = |meta: &mut SousMeta| {
            // Long enough ago that the back-off lets the next one go, and
            // the new board left a shell too.
            let mut r = Relaunches::load(&sous.dir()).unwrap_or_default();
            r.last = 0;
            r.save(&sous.dir()).unwrap_or_else(|e| unreachable!("{e}"));
            meta.board_block = BlockId::new("block:2").ok();
            meta.board_nonce = Some("n1".into());
            ensure_board(&rex, &home, &sous, meta, BoardFor::Keep).ok()
        };
        for n in 1..=board_keep::TELL_AFTER + 1 {
            assert_eq!(again(&mut meta), Some(BoardKept::Added));
            let expected = usize::from(n >= board_keep::TELL_AFTER);
            assert_eq!(queued(), expected, "after opening {n}");
        }
        // kitchn stopped before `told` was saved: the next try queues the
        // incident's key again, not a second line.
        let mut lost = Relaunches::load(&sous.dir()).unwrap_or_default();
        lost.told = false;
        lost.save(&sous.dir())
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(again(&mut meta), Some(BoardKept::Added));
        assert_eq!(queued(), 1, "one line for the incident");
    }

    #[test]
    fn a_board_pane_that_is_not_identified_is_never_closed_or_typed_into() {
        // A program that never said it is the board, a report without a
        // foreground or an exit, and a Rex that cannot say.
        for (report, refused) in [(EDITOR, false), ("{}", false), ("", true)] {
            let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
            let (home, mut meta, _) = board_fixture(tmp.path(), report);
            let rex = if refused {
                edit_rex(tmp.path(), "  *block:2*process) exit 4 ;;\n")
            } else {
                crate::test_rex::script_at(tmp.path())
            };
            let sous = Sous::new(&home, "eu");
            // Within its grace (it said so just now): nothing.
            let kept = ensure_board(&rex, &home, &sous, &mut meta, BoardFor::Keep);
            assert_eq!(kept.ok(), Some(BoardKept::Kept), "{report}");
            assert_eq!(
                crate::test_rex::calls(tmp.path()),
                "block call -s block:2 -b block:2 process\n"
            );
            // Silent past its grace, counted from the first sighting the
            // first pass recorded: a new board opens beside it, the pane
            // left as it is; a Rex that cannot say still gets nothing.
            crate::test_rex::board_said(&home, "eu", "block:2", "n1", 6, 0);
            if !refused {
                let seen = Relaunches::load(&sous.dir()).unwrap_or_default();
                assert!(
                    seen.unidentified_since.is_some(),
                    "{report}: first sighting"
                );
                Relaunches {
                    unidentified_since: Some(unix_now() - board_keep::GRACE),
                    ..seen
                }
                .save(&sous.dir())
                .unwrap_or_else(|e| unreachable!("{e}"));
            }
            let kept = ensure_board(&rex, &home, &sous, &mut meta, BoardFor::Keep);
            let calls = crate::test_rex::calls(tmp.path());
            assert!(
                !calls.contains("block close") && !calls.contains("send"),
                "{calls}"
            );
            if refused {
                assert_eq!(kept.ok(), Some(BoardKept::Kept));
            } else {
                assert_eq!(kept.ok(), Some(BoardKept::Added), "{report}");
                assert_eq!(meta.board_block, BlockId::new("block:3").ok());
            }
        }
    }

    #[test]
    fn a_missing_board_is_replaced_with_the_back_off_and_a_start_brings_one() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, mut meta, _) = board_fixture(tmp.path(), "");
        let rex = edit_rex(tmp.path(), "  *block:2*) exit 3 ;;\n");
        let sous = Sous::new(&home, "eu");
        assert_eq!(
            ensure_board(&rex, &home, &sous, &mut meta, BoardFor::Keep).ok(),
            Some(BoardKept::Added),
            "the first replacement is at once"
        );
        assert_eq!(attempts(&sous), 1, "counted");
        // Gone again at once: held.
        meta.board_block = BlockId::new("block:2").ok();
        fs::remove_file(tmp.path().join("calls")).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            ensure_board(&rex, &home, &sous, &mut meta, BoardFor::Keep).ok(),
            Some(BoardKept::Kept)
        );
        let mut unrecorded = SousMeta {
            board_block: None,
            ..meta.clone()
        };
        assert_eq!(
            ensure_board(&rex, &home, &sous, &mut unrecorded, BoardFor::Keep).ok(),
            Some(BoardKept::Kept),
            "no board recorded while a count is pending is no first setup"
        );
        assert!(!crate::test_rex::calls(tmp.path()).contains("split"));
        // A sous-chef's own start brings its board at once, counted.
        assert_eq!(
            ensure_board(&rex, &home, &sous, &mut unrecorded.clone(), BoardFor::Start).ok(),
            Some(BoardKept::Added)
        );
        assert_eq!(attempts(&sous), 2);
        // A damaged record: nothing opened on it.
        fs::write(sous.dir().join("board-relaunch.json"), "junk")
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(ensure_board(&rex, &home, &sous, &mut unrecorded, BoardFor::Keep).is_err());
    }

    #[test]
    fn a_failed_split_counts_and_a_new_board_is_recorded_before_anything_else() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, mut meta, _) = board_fixture(tmp.path(), EXITED);
        let rex = edit_rex(tmp.path(), "  split*) exit 4 ;;\n");
        let sous = Sous::new(&home, "eu");
        assert!(ensure_board(&rex, &home, &sous, &mut meta, BoardFor::Keep).is_err());
        assert_eq!(attempts(&sous), 1, "recorded before the split");
        let mut saved = sous.meta().unwrap_or_default();
        assert_eq!(saved.board_block, None);
        fs::remove_file(tmp.path().join("calls")).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            ensure_board(&rex, &home, &sous, &mut saved, BoardFor::Keep).ok(),
            Some(BoardKept::Kept),
            "held by the back-off"
        );
        assert!(!crate::test_rex::calls(tmp.path()).contains("split"));

        // When kitchn first asks Rex about the new board, it is already
        // recorded on disk (the fake shows it split right only then), so a
        // run stopped from there finds it.
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, mut meta, _) = board_fixture(tmp.path(), EXITED);
        let record = Sous::new(&home, "eu").dir().join("meta.json");
        let rex = edit_rex(
            tmp.path(),
            &format!(
                "{}  'session inspect'*) grep -q block:3 '{}' && echo '{}' || echo '{}'; exit 0 ;;\n",
                board_says(&home),
                record.display(),
                in_tab(0.8, false, false),
                in_tab(0.5, false, false)
            ),
        );
        let sous = Sous::new(&home, "eu");
        assert_eq!(
            ensure_board(&rex, &home, &sous, &mut meta, BoardFor::Keep).ok(),
            Some(BoardKept::Added)
        );
        let calls = crate::test_rex::calls(tmp.path());
        assert_eq!(
            calls.lines().filter(|l| l.starts_with("split ")).count(),
            1,
            "{calls}"
        );
        assert!(
            sous.meta()
                .and_then(|m| m.board_nonce)
                .is_some_and(|n| n != "n1")
        );

        // Rex split it evenly, the new board has not said it runs there,
        // and this Rex cannot resize it: left as it is, not closed.
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, mut meta, _) = board_fixture(tmp.path(), EXITED);
        let even = &format!(
            "  'session inspect'*) echo '{}'; exit 0 ;;\n",
            in_tab(0.5, true, true)
        );
        let rex = edit_rex(tmp.path(), even);
        let sous = Sous::new(&home, "eu");
        assert_eq!(
            ensure_board(&rex, &home, &sous, &mut meta, BoardFor::Keep).ok(),
            Some(BoardKept::Added)
        );
        let calls = crate::test_rex::calls(tmp.path());
        assert_eq!(
            calls.lines().filter(|l| l.starts_with("split ")).count(),
            1,
            "{calls}"
        );
        assert!(!calls.contains("block close -s block:3"), "{calls}");
        assert_eq!(meta.board_block, BlockId::new("block:3").ok());
    }

    /// The start of the call that sets the new board's share.
    const RESIZE: &str = "api call -s block:3 session.resize_pane ";

    /// The lines in `eu`'s feed about its new board pane.
    fn board_notes(home: &Home) -> Vec<String> {
        let task = task_id("eu").unwrap_or_else(|e| unreachable!("{e}"));
        kitchn_core::recent_activity(home, &task, 20)
            .into_iter()
            .map(|a| a.text)
            .filter(|t| t.contains("board pane"))
            .collect()
    }

    /// Arms of a Rex whose app shows the tab and evens the new split out,
    /// from the start or (`late`) once it sizes the pane; `resize` runs on
    /// the call that sets the share, which holds once `$set` exists.
    fn evened_out(dir: &Path, late: bool, resize: &str) -> String {
        let at = |name: &str| dir.join(name).display().to_string();
        let (sized, set) = (at("sized"), at("set"));
        format!(
            "  *size) : > '{sized}'; echo '{{\"desired\":[{{}}]}}'; exit 0 ;;\n  'api call'*) set='{set}'; {resize} ;;\n  'session inspect'*) if [ -e '{set}' ] || {{ {late} && [ ! -e '{sized}' ]; }}; then echo '{}'; else echo '{}'; fi; exit 0 ;;\n",
            in_tab(0.8, true, true),
            in_tab(0.5, true, true),
        )
    }

    #[test]
    fn a_shown_board_split_evenly_gets_its_share_back_in_place() {
        // Evened out at once, though the app never sizes the pane, or only
        // by the time it does; by a call that answers, or that fails once
        // it is done; and for a board that has not said it runs.
        for (late, done, says) in [
            (false, "exit 0", true),
            (true, "exit 0", true),
            (true, "exit 1", true),
            (false, "exit 0", false),
        ] {
            let case = format!("late {late}, {done}, says {says}");
            let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
            let (home, mut meta, _) = board_fixture(tmp.path(), EXITED);
            let mut arms = evened_out(tmp.path(), late, &format!(": > \"$set\"; {done}"));
            if says {
                arms.insert_str(0, &board_says(&home));
            }
            let rex = edit_rex(tmp.path(), &arms);
            let sous = Sous::new(&home, "eu");
            let kept = ensure_board(&rex, &home, &sous, &mut meta, BoardFor::Keep);
            assert_eq!(kept.ok(), Some(BoardKept::Added), "{case}");
            let calls = crate::test_rex::calls(tmp.path());
            assert_eq!(calls_of(tmp.path(), "split "), 1, "{case}: {calls}");
            assert_eq!(calls_of(tmp.path(), RESIZE), 1, "{case}: {calls}");
            assert_eq!(sizes_asked(tmp.path()), usize::from(late), "{case}");
            assert!(!calls.contains("block close -s block:3"), "{case}: {calls}");
            assert!(
                calls
                    .lines()
                    .last()
                    .is_some_and(|l| l.starts_with("session inspect")),
                "{case}: read back: {calls}"
            );
            assert_eq!(board_notes(&home), [] as [String; 0], "{case}");
            assert_eq!(attempts(&sous), 1, "{case}: one board, counted once");
            let saved = sous.meta().unwrap_or_default();
            assert_eq!(saved.board_block, BlockId::new("block:3").ok(), "{case}");
            assert_eq!(saved.board_nonce, meta.board_nonce, "{case}");
        }
    }

    #[test]
    fn a_board_whose_share_cannot_be_set_stays_and_the_feed_says_so_once() {
        for (resize, why) in [
            // This Rex has no such call, it refuses it, or it takes it and
            // the share stays as it was.
            (
                "echo 'no handler for method \"session.resize_pane\"' >&2; exit 3",
                "no handler for method",
            ),
            ("echo 'bad_request' >&2; exit 1", "bad_request"),
            ("exit 0", "does not show it"),
        ] {
            let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
            let (home, mut meta, _) = board_fixture(tmp.path(), EXITED);
            let arms = board_says(&home) + &evened_out(tmp.path(), false, resize);
            let rex = edit_rex(tmp.path(), &arms);
            let sous = Sous::new(&home, "eu");
            let kept = ensure_board(&rex, &home, &sous, &mut meta, BoardFor::Keep);
            assert_eq!(kept.ok(), Some(BoardKept::Added), "{why}");
            // The next passes find it running.
            for _ in 0..2 {
                let nonce = meta.board_nonce.clone().unwrap_or_default();
                crate::test_rex::board_said(&home, "eu", "block:3", &nonce, 6, unix_now() + 3600);
                let kept = ensure_board(&rex, &home, &sous, &mut meta, BoardFor::Keep);
                assert_eq!(kept.ok(), Some(BoardKept::Kept), "{why}");
            }
            let calls = crate::test_rex::calls(tmp.path());
            assert_eq!(calls_of(tmp.path(), "split "), 1, "{calls}");
            assert_eq!(calls_of(tmp.path(), RESIZE), 1, "{calls}");
            assert!(!calls.contains("block close -s block:3"), "{calls}");
            assert_eq!(meta.board_block, BlockId::new("block:3").ok());
            let notes = board_notes(&home);
            assert!(
                matches!(notes.as_slice(), [one] if one.contains("left open") && one.contains(why)),
                "{notes:?}"
            );
        }
    }

    #[test]
    fn a_board_size_is_waited_for_only_in_a_pane_an_app_claimed() {
        // Claimed, and sized at the third look: waited for. Its session's
        // tab but claimed by no app (another session is shown): not.
        for (owned, asked) in [(true, 3), (false, 0)] {
            let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
            let (home, mut meta, _) = board_fixture(tmp.path(), EXITED);
            let rex = edit_rex(
                tmp.path(),
                &format!(
                    "{}  *size) test \"$(grep -c ' size$' '{}')\" -ge 3 && echo '{{\"desired\":[{{}}]}}' || echo '{{\"desired\":[]}}'; exit 0 ;;\n  'session inspect'*) echo '{}'; exit 0 ;;\n",
                    board_says(&home),
                    tmp.path().join("calls").display(),
                    in_tab(0.8, true, owned),
                ),
            );
            let sous = Sous::new(&home, "eu");
            let kept = ensure_board(&rex, &home, &sous, &mut meta, BoardFor::Keep);
            assert_eq!(kept.ok(), Some(BoardKept::Added));
            let calls = crate::test_rex::calls(tmp.path());
            assert_eq!(sizes_asked(tmp.path()), asked, "claimed {owned}: {calls}");
            assert_eq!(calls_of(tmp.path(), "split "), 1, "{calls}");
            assert_eq!(calls_of(tmp.path(), "api call"), 0, "right: {calls}");
            assert!(!calls.contains("block close -s block:3"), "{calls}");
        }
    }

    #[test]
    fn a_board_whose_layout_rex_does_not_give_stays_and_the_feed_says_so() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, mut meta, _) = board_fixture(tmp.path(), EXITED);
        let rex = edit_rex(tmp.path(), "  'session inspect'*) exit 4 ;;\n");
        let sous = Sous::new(&home, "eu");
        let kept = ensure_board(&rex, &home, &sous, &mut meta, BoardFor::Keep);
        assert_eq!(kept.ok(), Some(BoardKept::Added));
        assert_eq!(meta.board_block, BlockId::new("block:3").ok());
        assert_eq!(calls_of(tmp.path(), "block close -s block:3"), 0);
        let feed = kitchn_core::recent_activity(
            &home,
            &task_id("eu").unwrap_or_else(|e| unreachable!("{e}")),
            5,
        );
        assert!(
            feed.iter().any(|a| a
                .text
                .starts_with("the share of its new board pane was not read")),
            "{feed:?}"
        );
    }

    #[test]
    fn a_start_that_did_not_finish_is_adopted_not_relaunched() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("home"));
        let sous = Sous::new(&home, "eu");
        let mut meta = SousMeta {
            name: "eu".into(),
            window: Some("window:1".into()),
            block: BlockId::new("block:1").ok(),
            board_block: BlockId::new("block:2").ok(),
            starting: Some("t".into()),
            ..SousMeta::default()
        };
        sous.save(&meta).unwrap_or_else(|e| unreachable!("{e}"));
        let rex = crate::test_rex::script(tmp.path(), "  'block inspect'*) exit 0 ;;");
        let kept = keep_open(&rex, &home, &sous, &mut meta, Trigger::Auto(Cause::Sweep));
        assert_eq!(kept.ok(), Some(Ensured::Open));
        assert_eq!(sous.meta().and_then(|m| m.starting), None);
        let calls = crate::test_rex::calls(tmp.path());
        assert!(
            calls
                .lines()
                .all(|l| l.starts_with("block inspect") || l.ends_with(" process")),
            "only reads: {calls}"
        );
        let feed = kitchn_core::recent_activity(
            &home,
            &task_id("eu").unwrap_or_else(|e| unreachable!("{e}")),
            5,
        );
        assert!(
            feed.iter()
                .any(|a| a.text.starts_with("adopted the pane of a start"))
        );
    }

    #[test]
    fn off_waits_for_a_start_and_closes_its_new_panes() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("home"));
        let sous = Sous::new(&home, "eu");
        let old = SousMeta {
            name: "eu".into(),
            block: BlockId::new("block:old").ok(),
            ..SousMeta::default()
        };
        sous.save(&old).unwrap_or_else(|e| unreachable!("{e}"));
        // The new agent runs pid 5 by its own record, the board pid 6 by its
        // own.
        let rex = crate::test_rex::script(
            tmp.path(),
            &format!(
                "  *block:board*process) echo '{RUNNING}'; exit 0 ;;\n  *block:new*process) echo '{{\"foreground\":{{\"pid\":5,\"name\":\"claude\"}}}}'; exit 0 ;;\n  'block close'*) exit 0 ;;"
            ),
        );
        crate::test_rex::agent_said(&home, "eu", "block:new");
        crate::test_rex::board_said(&home, "eu", "block:board", "n1", 6, unix_now());
        let start = SousLock::take(&sous.dir(), std::time::Duration::ZERO)
            .unwrap_or_else(|e| unreachable!("{e}"));
        let (h, r) = (home.clone(), rex.clone());
        let off = std::thread::spawn(move || turn_off(&r, &h, &Sous::new(&h, "eu")).is_ok());
        std::thread::sleep(std::time::Duration::from_millis(400));
        assert!(!sous.is_off(), "off waits for the start");
        sous.save(&SousMeta {
            block: BlockId::new("block:new").ok(),
            board_block: BlockId::new("block:board").ok(),
            board_nonce: Some("n1".into()),
            ..old
        })
        .unwrap_or_else(|e| unreachable!("{e}"));
        drop(start);
        assert!(off.join().unwrap_or(false));
        assert!(sous.is_off());
        let closes: Vec<String> = crate::test_rex::calls(tmp.path())
            .lines()
            .filter(|l| l.starts_with("block close"))
            .map(str::to_owned)
            .collect();
        assert_eq!(
            closes,
            [
                "block close -s block:new block:new",
                "block close -s block:board block:board"
            ]
        );
    }

    #[test]
    fn off_leaves_open_a_pane_whose_program_did_not_identify_itself() {
        // (agent pane, board pane) as Rex shows them: no record matches.
        for (agent, board) in [
            (EDITOR, EDITOR),
            (RESTORED_SHELL, RESTORED_SHELL),
            ("{}", "{}"),
        ] {
            let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
            let home = Home::new(tmp.path().join("home"));
            let sous = Sous::new(&home, "eu");
            sous.save(&SousMeta {
                name: "eu".into(),
                block: BlockId::new("block:1").ok(),
                board_block: BlockId::new("block:2").ok(),
                board_nonce: Some("n1".into()),
                ..SousMeta::default()
            })
            .unwrap_or_else(|e| unreachable!("{e}"));
            crate::test_rex::agent_said(&home, "eu", "block:1");
            let rex = crate::test_rex::script(
                tmp.path(),
                &format!(
                    "  *block:1*process) echo '{agent}'; exit 0 ;;\n  *block:2*process) echo '{board}'; exit 0 ;;\n  'block close'*) exit 0 ;;"
                ),
            );
            assert!(turn_off(&rex, &home, &sous).is_ok());
            assert!(sous.is_off());
            let calls = crate::test_rex::calls(tmp.path());
            assert!(!calls.contains("block close"), "{agent} {board}: {calls}");
        }
    }

    #[test]
    fn a_reopen_closes_only_a_board_that_identified_itself() {
        // (what Rex reports, closed?)
        let cases = [
            (RUNNING, true),
            (RESTORED_SHELL, true),
            (EXITED, true),
            // A program that never said it is the board, a report with
            // nothing in it, a Rex that cannot say: left open.
            (EDITOR, false),
            ("{}", false),
            ("", false),
        ];
        for (report, closed) in cases {
            let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
            let home = Home::new(tmp.path().join("home"));
            let sous = Sous::new(&home, "eu");
            let arm = if report.is_empty() {
                "  *process) exit 4 ;;".to_owned()
            } else {
                format!("  *process) echo '{report}'; exit 0 ;;")
            };
            let rex =
                crate::test_rex::script(tmp.path(), &format!("{arm}\n  'block close'*) exit 0 ;;"));
            crate::test_rex::board_said(&home, "eu", "block:2", "n1", 6, unix_now());
            let mut meta = SousMeta {
                block: BlockId::new("block:1").ok(),
                board_block: BlockId::new("block:2").ok(),
                board_nonce: Some("n1".into()),
                ..SousMeta::default()
            };
            assert!(close_old_board(&rex, &home, &sous, &mut meta).is_ok());
            assert_eq!(meta.board_block, None, "forgotten either way");
            assert_eq!(meta.board_nonce, None);
            let calls = crate::test_rex::calls(tmp.path());
            assert_eq!(calls.contains("block close"), closed, "{report}: {calls}");
        }
        // No board recorded: no call.
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("home"));
        let sous = Sous::new(&home, "eu");
        let rex = crate::test_rex::script(tmp.path(), "");
        let mut meta = SousMeta::default();
        assert!(close_old_board(&rex, &home, &sous, &mut meta).is_ok());
        assert_eq!(crate::test_rex::calls(tmp.path()), "");
        // A refused close of an idle board is an error.
        let down = crate::test_rex::script(
            tmp.path(),
            &format!("  *process) echo '{EXITED}'; exit 0 ;;\n  *) exit 4 ;;"),
        );
        crate::test_rex::board_said(&home, "eu", "block:2", "n1", 6, 0);
        let mut meta = SousMeta {
            board_block: BlockId::new("block:2").ok(),
            board_nonce: Some("n1".into()),
            ..SousMeta::default()
        };
        assert!(close_old_board(&down, &home, &sous, &mut meta).is_err());
    }

    #[test]
    fn meta_round_trips_and_keeps_unknown_fields() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let sous = Sous::new(&home, "eu");
        assert!(sous.meta().is_none());
        fs::create_dir_all(sous.dir()).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(
            sous.dir().join("meta.json"),
            r#"{"name":"eu","root":"/r","repo":"o/eu","uuid":"u","block":"block:1","later":7}"#,
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        let m = sous.meta().unwrap_or_else(|| unreachable!("record"));
        assert_eq!(m.extra.get("later"), Some(&serde_json::json!(7)));
        sous.save(&m).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(
            fs::read_to_string(sous.dir().join("meta.json"))
                .unwrap_or_default()
                .contains("\"later\":7")
        );
    }
}
