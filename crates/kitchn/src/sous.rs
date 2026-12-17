//! `kitchn souschef`: each repository's sous-chef, a Claude that coordinates
//! kitchn's work there and is always present: started with the first cook,
//! reopened when activity arrives, with the project's board under its pane.
//!
//! It is not a task: its record lives in `<home>/sous/<name>/`.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use kitchn_core::{
    BlockId, Briefs, Card, Home, Launch, Place, Reader, RexCli, SousBrief, SplitDirection,
    install_standards, role_card, standards_for,
};
use serde::{Deserialize, Serialize};

use crate::launch::{Interactive, kitchn_exe, repo_place, tab_command, tab_env};
use crate::repo::run;
use crate::util::{now_utc, say};

/// At most this many starts in [`START_WINDOW`] seconds: a sous-chef that
/// keeps dying must not be restarted in a loop.
const MAX_STARTS: usize = 3;
const START_WINDOW: u64 = 600;

/// A sous-chef's record.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SousMeta {
    /// The project's name (its checkout's folder).
    pub name: String,
    /// The main checkout.
    pub root: PathBuf,
    /// `owner/name`.
    pub repo: String,
    /// Its Claude session id, kept so a reopened sous-chef resumes.
    pub uuid: String,
    /// Its tab.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<String>,
    /// Its pane.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block: Option<BlockId>,
    /// The board pane under it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub board_block: Option<BlockId>,
    /// When it last started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    /// Fields this version does not know, kept as they are.
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// A project's sous-chef folder.
/// The sous-chef whose tab runs as task `id` (`<project>-sous`), if any.
pub fn of_task(home: &Home, id: &str) -> Option<SousMeta> {
    let name = id.strip_suffix("-sous")?;
    Sous::new(home, name).meta()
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

    fn dir(&self) -> PathBuf {
        self.home.root().join("sous").join(&self.name)
    }

    /// Its record, if it was ever started.
    pub fn meta(&self) -> Option<SousMeta> {
        fs::read_to_string(self.dir().join("meta.json"))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
    }

    pub(crate) fn save(&self, meta: &SousMeta) -> Result<()> {
        let dir = self.dir();
        fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        let tmp = dir.join("meta.json.tmp");
        fs::write(&tmp, serde_json::to_string(meta)?)
            .with_context(|| format!("writing {}", tmp.display()))?;
        fs::rename(&tmp, dir.join("meta.json")).context("saving the sous-chef record")
    }

    /// Whether the owner turned it off (`kitchn souschef off`).
    pub fn is_off(&self) -> bool {
        self.dir().join("off").exists()
    }

    fn journal(&self) -> PathBuf {
        self.dir().join("journal.md")
    }

    /// Records a start; refuses past [`MAX_STARTS`] in the window.
    fn note_start(&self, now: u64, force: bool) -> Result<()> {
        fs::create_dir_all(self.dir())
            .with_context(|| format!("creating {}", self.dir().display()))?;
        let path = self.dir().join("starts");
        let recent: Vec<u64> = if force {
            Vec::new()
        } else {
            fs::read_to_string(&path)
                .unwrap_or_default()
                .lines()
                .filter_map(|l| l.trim().parse().ok())
                .filter(|t| now.saturating_sub(*t) < START_WINDOW)
                .collect()
        };
        if recent.len() >= MAX_STARTS {
            bail!(
                "the {} sous-chef started {MAX_STARTS} times in 10 minutes; not again (kitchn souschef --force)",
                self.name
            );
        }
        let mut lines: Vec<String> = recent.iter().map(u64::to_string).collect();
        lines.push(now.to_string());
        fs::write(&path, lines.join("\n") + "\n").context("recording the start")
    }
}

/// Whether a Claude session with this id has run (it then has a transcript).
fn session_exists(uuid: &str) -> bool {
    let Some(home) = std::env::var_os("HOME") else {
        return false;
    };
    let projects = PathBuf::from(home).join(".claude/projects");
    fs::read_dir(projects).is_ok_and(|dirs| {
        dirs.filter_map(std::result::Result::ok)
            .any(|d| d.path().join(format!("{uuid}.jsonl")).is_file())
    })
}

fn alive(rex: &RexCli, block: Option<&BlockId>) -> bool {
    block.is_some_and(|b| rex.pane_exists(b).unwrap_or(false))
}

/// The project behind a folder: its checkout, name, and GitHub name (from the
/// sous-chef's record when there is one, to spare a `gh` call).
fn project(home: &Home, dir: &Path) -> Result<(PathBuf, String, String)> {
    // A workspace folder, or a checkout inside a booted one: the workspace.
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
    let slug = match Sous::new(home, &name)
        .meta()
        .map(|m| m.repo)
        .filter(|r| !r.is_empty())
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
    Ok(Briefs::new()?.render(
        "sous.md",
        &SousBrief {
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
                .map(|c| c.for_project(&sous.name).skills)
                .unwrap_or_default(),
            members: members
                .iter()
                .map(|(name, host)| format!("{name} · {}", host.describe()))
                .collect(),
        },
    )?)
}

/// The project's board above the sous-chef, as the tab's main pane (the top
/// two thirds; the agent keeps the bottom third); re-added when gone.
fn ensure_board(rex: &RexCli, home: &Home, sous: &Sous<'_>, meta: &mut SousMeta) -> Result<()> {
    let (Some(block), Some(window)) = (meta.block.clone(), meta.window.clone()) else {
        return Ok(());
    };
    if alive(rex, meta.board_block.as_ref()) {
        return Ok(());
    }
    let share = kitchn_core::Config::load(home).map_or(80, |c| c.board_share.clamp(20, 90));
    let wait = std::time::Duration::from_secs(15);
    // Split a pane only once a window has sized it.
    rex.wait_laid_out(&block, wait)?;
    let launch = Launch {
        title: format!("board · {}", sous.name),
        cwd: meta.root.clone(),
        env: tab_env(home, &format!("{}-board", sous.name), &meta.root),
        command: tab_command(&kitchn_exe(), &["board".into(), sous.name.clone()]),
        place: Place::Split {
            anchor: block.clone(),
            window,
            direction: SplitDirection::Above,
            // Rex gives the new pane (the board) this share.
            ratio: share,
        },
    };
    let mut pane = rex.open(&launch)?;
    // Rex sometimes splits a freshly made pane evenly whatever the share
    // asked; then the board is added again once, which takes.
    if let (Some(board), Some(agent)) = (
        rex.wait_laid_out(&pane.block, wait)?,
        rex.wait_laid_out(&block, wait)?,
    ) && !share_holds(board, agent, share)
    {
        rex.close_block(&pane.block)?;
        std::thread::sleep(std::time::Duration::from_millis(500));
        pane = rex.open(&launch)?;
    }
    meta.board_block = Some(pane.block);
    sous.save(meta)
}

/// Whether a board of `board` rows over an agent of `agent` rows is within
/// ten points of `share` percent.
fn share_holds(board: u16, agent: u16, share: u8) -> bool {
    let total = u32::from(board) + u32::from(agent);
    total == 0 || (u32::from(board) * 100 / total).abs_diff(u32::from(share)) <= 10
}

/// Starts or reopens the project's sous-chef; `first` rides in its first
/// message so events that woke it are not typed into a Claude still starting.
/// `Ok(false)` when it is off.
pub fn ensure(dir: &Path, first: Option<&str>, force: bool) -> Result<bool> {
    let home = Home::from_env()?;
    let rex = RexCli::from_env();
    let (root, name, slug) = project(&home, dir)?;
    let sous = Sous::new(&home, &name);
    if sous.is_off() {
        eprintln!(
            "kitchn: the {name} sous-chef is off (kitchn souschef on -C {})",
            root.display()
        );
        return Ok(false);
    }
    let mut meta = sous.meta().unwrap_or_default();
    if alive(&rex, meta.block.as_ref()) {
        ensure_board(&rex, &home, &sous, &mut meta)?;
        return Ok(true);
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    sous.note_start(now, force)?;
    if !sous.journal().is_file() {
        fs::write(sous.journal(), format!("# Sous-chef journal: {slug}\n\n"))
            .context("starting the journal")?;
    }
    if meta.uuid.is_empty() {
        meta.uuid = uuid::Uuid::new_v4().to_string();
    }
    let label = format!("sous-chef · {name}");
    let model = kitchn_core::Config::load(&home)?
        .for_project(&name)
        .station(kitchn_core::Post::SousChef)
        .1;
    let (mut args, prompt) = if session_exists(&meta.uuid) {
        let mut text =
            "You were reopened. Read your journal, run kitchn status, and carry on.".to_owned();
        if let Some(f) = first {
            text = format!("{text} {f}");
        }
        (vec!["--resume".to_owned(), meta.uuid.clone()], text)
    } else {
        let mut text = brief(&home, &sous, &root, &slug)?;
        // Kept so `kitchn brief <project>` shows what it was told.
        fs::write(sous.dir().join("brief.md"), &text).context("writing the sous-chef brief")?;
        if let Some(f) = first {
            text = format!("{text}\n\n{f}");
        }
        (
            vec![
                "--session-id".to_owned(),
                meta.uuid.clone(),
                "--name".to_owned(),
                label.clone(),
            ],
            text,
        )
    };
    args.extend(model.into_iter().flat_map(|m| ["--model".to_owned(), m]));
    let pane = Interactive {
        title: label,
        cwd: &root,
        task_id: &format!("{name}-sous"),
        agent: kitchn_core::Agent::Claude,
        args,
        prompt,
        place: repo_place(&rex, &name)?,
    }
    .open(&rex, &home)?;
    meta = SousMeta {
        name: name.clone(),
        root,
        repo: slug,
        window: Some(pane.window),
        block: Some(pane.block),
        board_block: None,
        started_at: Some(now_utc()),
        ..meta
    };
    sous.save(&meta)?;
    ensure_board(&rex, &home, &sous, &mut meta)?;
    // The watcher carries its events: start it in this session if it is not running.
    if let Some(b) = &meta.block {
        crate::watch::start_tab(&home, b.as_str())?;
    }
    say(&format!("Started the {name} sous-chef"));
    Ok(true)
}

/// Types a line into the sous-chef; a closed one is reopened with the line.
pub fn tell(dir: &Path, text: &str) -> Result<()> {
    let home = Home::from_env()?;
    let rex = RexCli::from_env();
    let (_, name, _) = project(&home, dir)?;
    let sous = Sous::new(&home, &name);
    if sous.is_off() {
        return Ok(());
    }
    match sous
        .meta()
        .and_then(|m| m.block)
        .filter(|b| rex.pane_exists(b).unwrap_or(false))
    {
        Some(block) => Ok(rex.send_line(&block, text)?),
        None => ensure(dir, Some(text), false).map(drop),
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
        fs::create_dir_all(sous.dir())?;
        fs::write(&off, "").context("turning it off")?;
        if let Some(m) = sous.meta() {
            for b in [m.block, m.board_block].into_iter().flatten() {
                rex.close_block(&b)?;
            }
        }
        say(&format!("The {name} sous-chef is off"));
        Ok(())
    }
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
                o.insert("alive".into(), alive(&rex, m.block.as_ref()).into());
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
    fn an_even_split_misses_an_eighty_share() {
        assert!(share_holds(58, 12, 80));
        assert!(!share_holds(35, 35, 80));
        assert!(share_holds(35, 35, 50));
        assert!(share_holds(0, 0, 80));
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
            "--force clears the count"
        );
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
