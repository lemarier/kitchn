//! `kitchn dishwash --empty` and `--trim`: deleting what the trash holds
//! with the tools' own commands (`docs/design/dishwash-trash.md`).
//!
//! `--empty` takes a trash entry only when its records hold: its manifest is
//! valid and no restore of it is under way, its folder is directly in the
//! trash and no symlink, its task record is released, unprotected and still
//! names it, no task uses it, Git lists it with the checkout that was moved,
//! and its pin names its HEAD. The preview says where its commits are besides
//! the pin (pushed, merged, or pin only). Confirmed, it runs `git worktree
//! remove <path>` without `--force`: Git refuses a tree with changes,
//! untracked files or a lock, and its refusal keeps the entry. Then the task
//! record gets `trash_emptied_at` and the manifest moves to `trash/emptied/`,
//! from which `--restore` checks the work out again from its branch or pin.
//! An entry whose checkout is already gone, and that Git no longer lists, is
//! finished the same way, so a run cut short is completed by the next one.
//!
//! The preview prints a token: a digest of what it would do, entry by entry
//! (manifest, path, checkout, `git status`, sizes). `--confirm=<token>`
//! acts only when a fresh judgment gives the same token; otherwise nothing
//! is deleted. Each entry is then judged once more, measured with no lock,
//! and at last under the house lock, held for that entry's removal alone.
//!
//! `--trim` ([`trim`]) runs `cargo clean` and removes `node_modules/`.

mod show;
mod trim;

pub use show::trash_line;
pub use trim::{Build, build_output, trim, trim_build};

use std::fmt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use kitchn_core::{COOK_REPORT, Home, PLAN_DIR, TaskId, TaskMeta};

use super::{
    Keep, TrashEntry, checkout_of, entries, git_in, git_ok, invalid, manifest_path, order_key,
    ref_value, reopen_all, same_path, trash_dir, used,
};
use crate::util::now_utc;

/// Why a trash entry or a worktree stays.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stay {
    /// A task uses it, it is protected, a record is unreadable, it changed,
    /// or Git could not answer.
    Check(Keep),
    /// Its manifest is unreadable or does not match what kitchn writes.
    Manifest(String),
    /// Its folder is not a folder directly in the trash.
    Outside(String),
    /// Its task record no longer names it.
    Moved,
    /// Its task record is not released (a release may have been cut short).
    NotReleased,
    /// Git does not list it as a worktree of its repository.
    Unlisted,
    /// A restore of it was cut short.
    Restoring,
    /// Its pin is gone or names another commit.
    Pin,
    /// Git or cargo refused, in its own words.
    Refused(String),
    /// Ignored paths that are neither build output nor kitchn's own
    /// archived files: `git worktree remove` would delete them.
    Ignored(Vec<String>),
}

/// `items`, the first three, then how many more.
fn few(items: &[String]) -> String {
    let text = items
        .iter()
        .take(3)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    match items.len().checked_sub(3) {
        Some(more) if more > 0 => format!("{text} and {more} more"),
        Some(_) | None => text,
    }
}

impl fmt::Display for Stay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Check(keep) => write!(f, "{keep}"),
            Self::Manifest(why) => write!(f, "its manifest cannot be trusted: {why}"),
            Self::Outside(why) | Self::Refused(why) => f.write_str(why),
            Self::Moved => f.write_str("its task record no longer names it"),
            Self::NotReleased => {
                f.write_str("its task is not released (kitchn dishwash finishes a release)")
            }
            Self::Unlisted => f.write_str("git does not list it as a worktree of its repository"),
            Self::Restoring => {
                f.write_str("a restore was cut short (kitchn dishwash --restore finishes it)")
            }
            Self::Pin => f.write_str("its pin is gone or no longer names its HEAD"),
            Self::Ignored(paths) => {
                write!(f, "ignored files outside build output: {}", few(paths))
            }
        }
    }
}

/// Where an entry's commits are besides its pin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Evidence {
    /// On origin's copy of its own branch.
    Pushed,
    /// On another local or remote-tracking branch.
    Merged,
    /// Only in its pin (and its own local branch, if any).
    PinOnly,
}

impl fmt::Display for Evidence {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Pushed => "pushed",
            Self::Merged => "merged",
            Self::PinOnly => "pin only",
        })
    }
}

/// Where `head` is in `repo` besides kitchn's pin. Only branches
/// (`refs/heads/*`) and remote-tracking branches (`refs/remotes/*`) count,
/// read locally (no network: the pin keeps the commit whatever this says).
fn evidence(repo: &Path, head: &str, branch: Option<&str>) -> std::result::Result<Evidence, Stay> {
    let out = git_ok(
        repo,
        &[
            "for-each-ref",
            "--contains",
            head,
            "--format=%(refname)",
            "refs/heads",
            "refs/remotes",
        ],
    )
    .map_err(Stay::Check)?;
    let short = branch.and_then(|b| b.strip_prefix("refs/heads/"));
    let pushed = short.map(|s| format!("refs/remotes/origin/{s}"));
    let mut found = Evidence::PinOnly;
    for name in out.lines() {
        if Some(name) == pushed.as_deref() {
            return Ok(Evidence::Pushed);
        }
        if Some(name) != branch && !name.ends_with("/HEAD") {
            found = Evidence::Merged;
        }
    }
    Ok(found)
}

/// What a judgment measured and found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Assessed {
    /// Bytes on disk, when measured.
    pub size: Option<u64>,
    /// Bytes of build output, when measured.
    pub rebuildable: Option<u64>,
    /// Where its commits are, for `--empty`.
    pub evidence: Option<Evidence>,
    /// The folders, relative to the checkout, where `--trim` runs `cargo
    /// clean` (`.` for the top).
    pub cargo: Vec<String>,
    /// The `node_modules/` folders `--trim` removes, relative.
    pub node: Vec<String>,
    /// The target folder `cargo clean` empties for each of `cargo`,
    /// resolved.
    pub targets: Vec<PathBuf>,
    /// Each path an effect touches with its real path, cargo's target
    /// folders, and the environment cargo reads, as judged.
    pub paths: Vec<String>,
    /// `git status --porcelain --branch` of the checkout, as judged.
    status: String,
    /// Git's record of the worktree (`git worktree list`), lock included.
    registration: String,
}

/// Bytes `path` holds on disk, not following links; an unreadable part
/// counts as nothing.
pub fn size_of(path: &Path) -> u64 {
    use std::os::unix::fs::MetadataExt;
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return 0;
    };
    let own = meta.blocks().saturating_mul(512);
    if !meta.is_dir() {
        return own;
    }
    std::fs::read_dir(path)
        .into_iter()
        .flatten()
        .flatten()
        .fold(own, |sum, item| sum.saturating_add(size_of(&item.path())))
}

/// `git status --porcelain --branch` at `at`, untracked files listed one
/// by one.
fn status(at: &Path) -> std::result::Result<String, Stay> {
    git_ok(
        at,
        &[
            "--no-optional-locks",
            "status",
            "--porcelain",
            "--branch",
            "--untracked-files=all",
        ],
    )
    .map_err(Stay::Check)
}

/// Git's record of the worktree at `path` in `repo` (`git worktree list
/// --porcelain`: HEAD, branch, lock), if it lists one.
fn registration(repo: &Path, path: &Path) -> std::result::Result<Option<String>, Stay> {
    let out = git_ok(repo, &["worktree", "list", "--porcelain", "-z"]).map_err(Stay::Check)?;
    Ok(out
        .split("\0\0")
        .find(|block| {
            block
                .split('\0')
                .find_map(|l| l.strip_prefix("worktree "))
                .is_some_and(|p| same_path(Path::new(p), path))
        })
        .map(|block| block.replace('\0', "\n")))
}

/// Whether `git worktree list` in `repo` names `path`.
fn listed(repo: &Path, path: &Path) -> std::result::Result<bool, Stay> {
    registration(repo, path).map(|r| r.is_some())
}

/// A real folder (no symlink) directly in `dir`.
fn directly_in(dir: &Path, path: &Path) -> std::result::Result<(), Stay> {
    let meta = std::fs::symlink_metadata(path)
        .map_err(|e| Stay::Outside(format!("reading {}: {e}", path.display())))?;
    if meta.file_type().is_symlink() {
        return Err(Stay::Outside(format!("{} is a symlink", path.display())));
    }
    if !meta.is_dir() {
        return Err(Stay::Outside(format!("{} is not a folder", path.display())));
    }
    let (Ok(at), Ok(dir)) = (std::fs::canonicalize(path), std::fs::canonicalize(dir)) else {
        return Err(Stay::Outside(format!(
            "{} cannot be resolved",
            path.display()
        )));
    };
    if at.parent() == Some(dir.as_path()) {
        Ok(())
    } else {
        Err(Stay::Outside(format!(
            "{} is not directly in {}",
            at.display(),
            dir.display()
        )))
    }
}

/// The records a trash entry needs: a valid manifest no restore is
/// working on, and a released, unprotected task record that names it.
fn trash_record(
    home: &Home,
    name: &str,
    entry: &TrashEntry,
) -> std::result::Result<TaskMeta, Stay> {
    if let Some(why) = invalid(home, name, entry) {
        return Err(Stay::Manifest(why));
    }
    if entry.restoring_at.is_some() {
        return Err(Stay::Restoring);
    }
    let id = TaskId::new(&entry.task).map_err(|e| Stay::Manifest(e.to_string()))?;
    let record = home
        .load(&id)
        .map_err(|e| Stay::Check(Keep::Unreadable(e.to_string())))?;
    if record.extra_str("trash_path").as_deref() != entry.path.to_str() {
        return Err(Stay::Moved);
    }
    if record.released_at.is_none() {
        return Err(Stay::NotReleased);
    }
    if record.extra_str("protected_at").is_some() {
        return Err(Stay::Check(Keep::Protected));
    }
    Ok(record)
}

/// The entry's folder holds the checkout that was moved: directly in the
/// trash, listed by Git, used by no task.
fn trash_place(home: &Home, entry: &TrashEntry) -> std::result::Result<(), Stay> {
    directly_in(&trash_dir(home), &entry.path)?;
    if !listed(&entry.repo, &entry.path)? {
        return Err(Stay::Unlisted);
    }
    match checkout_of(&entry.path) {
        Ok(now) if now == entry.checkout => {}
        Ok(_) => return Err(Stay::Check(Keep::Changed("the checkout in the trash"))),
        Err(keep) => return Err(Stay::Check(keep)),
    }
    used(home, &entry.path).map_or(Ok(()), |keep| Err(Stay::Check(keep)))
}

/// Its pin names its HEAD.
fn pinned(entry: &TrashEntry) -> std::result::Result<(), Stay> {
    match ref_value(&entry.repo, &entry.pin) {
        Ok(Some(sha)) if sha == entry.checkout.head => Ok(()),
        Ok(_) => Err(Stay::Pin),
        Err(keep) => Err(Stay::Check(keep)),
    }
}

/// Whether something is at `p`; unreadable is an error.
fn exists(p: &Path) -> std::result::Result<bool, Stay> {
    std::fs::symlink_metadata(p).map(|_| true).or_else(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            Ok(false)
        } else {
            Err(Stay::Outside(format!("reading {}: {e}", p.display())))
        }
    })
}

/// Whether every file under `from` is a plain file with the same bytes
/// at the same place under `to`.
fn same_files(from: &Path, to: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(from) else {
        return false;
    };
    if meta.is_file() {
        return std::fs::read(from).ok() == std::fs::read(to).ok();
    }
    meta.is_dir()
        && std::fs::read_dir(from).is_ok_and(|list| {
            list.flatten()
                .all(|item| same_files(&item.path(), &to.join(item.file_name())))
        })
}

/// Before `git worktree remove` takes ignored files with the checkout:
/// every ignored path in `at` must be build output `--trim` would also
/// take (`target/` next to a tracked `Cargo.toml`, `node_modules/` next to
/// a tracked lockfile), or kitchn's report or plan, the same as their copy
/// in the task's folder `archive`. Anything else (a `.env`, a local
/// database) keeps the entry.
fn only_build_output(at: &Path, archive: &Path) -> std::result::Result<(), Stay> {
    let out = git_ok(
        at,
        &[
            "ls-files",
            "-z",
            "--others",
            "--ignored",
            "--exclude-standard",
            "--directory",
        ],
    )
    .map_err(Stay::Check)?;
    let (cargo, node) = trim::candidates(at)?;
    let built: Vec<String> = cargo
        .iter()
        .map(|d| trim::joined(d, "target"))
        .chain(node)
        .collect();
    let others: Vec<String> = out
        .split('\0')
        .map(|p| p.trim_end_matches('/'))
        .filter(|p| !p.is_empty() && !built.iter().any(|b| b == p))
        .filter(|p| {
            let copy = match *p {
                COOK_REPORT => archive.join("report.md"),
                PLAN_DIR => archive.join("plan"),
                _ => return true,
            };
            !same_files(&at.join(p), &copy)
        })
        .map(str::to_owned)
        .collect();
    if others.is_empty() {
        Ok(())
    } else {
        Err(Stay::Ignored(others))
    }
}

/// Where emptied manifests go.
fn emptied_dir(home: &Home) -> PathBuf {
    trash_dir(home).join("emptied")
}

/// What a run does, or did, with an entry or a worktree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Remove the entry's checkout (`git worktree remove`).
    Empty,
    /// Record an entry whose checkout is already gone as emptied.
    Finish,
    /// Delete build output (`cargo clean`, `node_modules/`).
    Trim,
}

impl Action {
    #[cfg(test)]
    const fn word(self) -> &'static str {
        match self {
            Self::Empty => "empty",
            Self::Finish => "finish",
            Self::Trim => "trim",
        }
    }
}

/// What happened, or would, to one trash entry or worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The preview: what it would do.
    Would(Action),
    /// Done.
    Done(Action),
    /// It stays.
    Kept(Stay),
    /// Some effects were done, then one was refused or failed: what was
    /// done and why the rest was not.
    Partial(String),
    /// Something failed after an effect; the next preview says what is left.
    Failed(String),
}

/// What a row acts on.
#[derive(Debug, Clone)]
enum Subject {
    /// A trash entry, by its manifest.
    Entry(TrashEntry),
    /// A worktree for `--trim`.
    Target(trim::Target),
    /// A manifest that cannot be read.
    Unreadable,
}

/// One line of `--empty` or `--trim`.
#[derive(Debug, Clone)]
pub struct Row {
    /// The trash entry's name, or the task whose worktree it is.
    pub name: String,
    /// The folder.
    pub path: PathBuf,
    /// When it was trashed; `None` for a worktree outside the trash.
    pub trashed_at: Option<String>,
    /// What was measured.
    pub assessed: Assessed,
    /// What happened.
    pub outcome: Outcome,
    /// What it acts on.
    subject: Subject,
}

impl Row {
    fn new(name: &str, path: &Path, trashed_at: Option<&str>, subject: Subject) -> Self {
        Self {
            name: name.to_owned(),
            path: path.to_path_buf(),
            trashed_at: trashed_at.map(str::to_owned),
            assessed: Assessed::default(),
            outcome: Outcome::Kept(Stay::Unlisted),
            subject,
        }
    }

    /// The line the tests read.
    #[cfg(test)]
    fn ledger(&self) -> String {
        match &self.outcome {
            Outcome::Would(a) => format!("would {} {}", a.word(), self.name),
            Outcome::Done(a) => format!("done {} {}", a.word(), self.name),
            Outcome::Kept(why) => format!("keep {}: {why}", self.name),
            Outcome::Partial(why) => format!("partial {}: {why}", self.name),
            Outcome::Failed(why) => format!("failed {}: {why}", self.name),
        }
    }

    /// What binds a confirmation to this row: its action and everything
    /// judged.
    fn fingerprint(&self) -> String {
        let subject = match &self.subject {
            Subject::Entry(e) => serde_json::to_string(e).unwrap_or_default(),
            Subject::Target(t) => t.fingerprint(),
            Subject::Unreadable => String::new(),
        };
        format!(
            "{:?}\t{}\t{}\t{subject}\t{:?}",
            self.outcome,
            self.name,
            self.path.display(),
            self.assessed,
        )
    }
}

/// The digest of what `rows` would do: the token a confirmation must give.
fn token(rows: &[Row]) -> Result<String> {
    let mut acts: Vec<String> = rows
        .iter()
        .filter(|r| matches!(r.outcome, Outcome::Would(_)))
        .map(Row::fingerprint)
        .collect();
    acts.sort();
    match git_in(
        Path::new("/"),
        &["hash-object", "--stdin"],
        &acts.join("\n"),
    ) {
        Ok((Some(0), out)) => Ok(out.trim().chars().take(12).collect()),
        Ok((code, _)) => bail!("git hash-object exited with {code:?}"),
        Err(keep) => bail!("{keep}"),
    }
}

/// What a preview plans for one entry.
/// `sizes` are those of an earlier judgment, instead of measuring again.
fn plan_entry(home: &Home, name: &str, entry: &TrashEntry, sizes: Option<&Assessed>) -> Row {
    let mut row = Row::new(
        name,
        &entry.path,
        Some(&entry.trashed_at),
        Subject::Entry(entry.clone()),
    );
    let mut a = Assessed::default();
    row.outcome = match judge_entry(home, name, entry, sizes, &mut a) {
        Ok(action) => Outcome::Would(action),
        Err(why) => Outcome::Kept(why),
    };
    row.assessed = a;
    row
}

/// Judges one entry, filling `a`: what `--empty` would do with it.
fn judge_entry(
    home: &Home,
    name: &str,
    entry: &TrashEntry,
    sizes: Option<&Assessed>,
    a: &mut Assessed,
) -> std::result::Result<Action, Stay> {
    let record = trash_record(home, name, entry)?;
    pinned(entry)?;
    a.evidence = Some(evidence(
        &entry.repo,
        &entry.checkout.head,
        entry.checkout.branch.as_deref(),
    )?);
    // A run cut short after Git removed the checkout: only the records
    // are left to write.
    if !exists(&entry.path)? {
        return if listed(&entry.repo, &entry.path)? {
            Err(Stay::Outside(format!(
                "{} is gone but git still lists it (git worktree prune)",
                entry.path.display()
            )))
        } else {
            Ok(Action::Finish)
        };
    }
    trash_place(home, entry)?;
    only_build_output(&entry.path, &home.task_dir(&record.id))?;
    a.status = status(&entry.path)?;
    a.registration = registration(&entry.repo, &entry.path)?.unwrap_or_default();
    if let Some(known) = sizes {
        a.size = known.size;
        a.rebuildable = known.rebuildable;
        return Ok(Action::Empty);
    }
    a.size = Some(size_of(&entry.path));
    // An estimate for the preview: the build output --trim would look at.
    a.rebuildable = Some(trim::candidates(&entry.path).map_or(0, |(cargo, node)| {
        trim::build_size(&entry.path, &cargo, &node)
    }));
    Ok(Action::Empty)
}

/// The task record told (only if it still names this entry), then the
/// manifest moved to `trash/emptied/`.
fn finish(home: &Home, name: &str, entry: &TrashEntry) -> std::result::Result<(), String> {
    let now = now_utc();
    let id = TaskId::new(&entry.task).map_err(|e| e.to_string())?;
    let mut m = home.load(&id).map_err(|e| e.to_string())?;
    if m.extra_str("trash_path").as_deref() == entry.path.to_str()
        && m.extra_str("trash_emptied_at").is_none()
    {
        m.extra
            .insert("trash_emptied_at".into(), now.clone().into());
        home.save(&m).map_err(|e| e.to_string())?;
    }
    let mut done = entry.clone();
    done.emptied_at = Some(now);
    let dir = emptied_dir(home);
    kitchn_core::private::create_dir_all(&dir)
        .map_err(|e| format!("creating {}: {e}", dir.display()))?;
    let text = serde_json::to_string_pretty(&done).map_err(|e| e.to_string())?;
    let tmp = dir.join(format!(".{name}.json.tmp"));
    kitchn_core::private::write(&tmp, text)
        .map_err(|e| format!("writing {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, dir.join(format!("{name}.json")))
        .map_err(|e| format!("saving the emptied manifest: {e}"))?;
    std::fs::remove_file(manifest_path(home, name))
        .map_err(|e| format!("removing the manifest of {name}: {e}"))
}

/// How long `git` or `cargo` may run while the house lock is held.
const TOOL_LIMIT: Duration = Duration::from_secs(600);

/// Why a tool did not finish.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ToolError {
    /// It refused, in its own words: nothing was done.
    Refused(String),
    /// It could not be run, or ran out of time: what it did is unknown.
    Unsure(String),
}

/// Reads a child's pipe to the end on its own thread.
fn drain<R: std::io::Read + Send + 'static>(pipe: Option<R>) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut p) = pipe {
            let _ = p.read_to_end(&mut buf);
        }
        buf
    })
}

/// Runs `program args…` in `dir` for at most [`TOOL_LIMIT`]: what it
/// printed, or why it did not finish.
fn tool(program: &Path, args: &[&str], dir: &Path) -> std::result::Result<String, ToolError> {
    let shown = format!("{} {}", program.display(), args.join(" "));
    let mut child = Command::new(program)
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| ToolError::Unsure(format!("running {shown}: {e}")))?;
    let out = drain(child.stdout.take());
    let err = drain(child.stderr.take());
    let deadline = Instant::now() + TOOL_LIMIT;
    let status = match kitchn_core::child::wait_until(&mut child, deadline) {
        Ok(Some(status)) => status,
        Ok(None) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(ToolError::Unsure(format!(
                "{shown} ran out of time after {}s",
                TOOL_LIMIT.as_secs()
            )));
        }
        Err(e) => return Err(ToolError::Unsure(format!("waiting for {shown}: {e}"))),
    };
    let out = String::from_utf8_lossy(&out.join().unwrap_or_default()).into_owned();
    let said = String::from_utf8_lossy(&err.join().unwrap_or_default())
        .trim()
        .to_owned();
    if status.success() {
        Ok(out)
    } else if said.is_empty() {
        Err(ToolError::Refused(format!(
            "{shown} exited with {:?}",
            status.code()
        )))
    } else {
        Err(ToolError::Refused(said))
    }
}

/// The manifest on disk now.
fn reread(home: &Home, name: &str) -> Option<TrashEntry> {
    std::fs::read_to_string(manifest_path(home, name))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
}

/// Carries out what a row's preview planned, after its token matched.
fn run_entry(home: &Home, row: &Row) -> Outcome {
    let (Subject::Entry(entry), Outcome::Would(action)) = (&row.subject, &row.outcome) else {
        return row.outcome.clone();
    };
    // Judged again right before its own effect, not only with the batch:
    // its manifest, records, HEAD, branch, status and Git's record of it.
    let same = |sizes| {
        reread(home, &row.name).is_some_and(|now| now == *entry)
            && plan_entry(home, &row.name, entry, sizes).fingerprint() == row.fingerprint()
    };
    let changed = || Outcome::Kept(Stay::Check(Keep::Changed("the entry")));
    // Measured with no lock, which answers wait for: that can take long.
    if !same(None) {
        return changed();
    }
    let _house = match home.lock() {
        Ok(held) => held,
        Err(e) => return Outcome::Kept(Stay::Check(Keep::Unknown(e.to_string()))),
    };
    if !same(Some(&row.assessed)) {
        return changed();
    }
    if *action == Action::Empty {
        let Some(path) = entry.path.to_str() else {
            return Outcome::Kept(Stay::Outside("its path is not UTF-8".into()));
        };
        // Without --force: git refuses changes, untracked files and locks.
        match tool(Path::new("git"), &["worktree", "remove", path], &entry.repo) {
            Ok(_) => {}
            Err(ToolError::Refused(said)) => return Outcome::Kept(Stay::Refused(said)),
            Err(ToolError::Unsure(why)) => return Outcome::Failed(why),
        }
    }
    match finish(home, &row.name, entry) {
        Ok(()) => Outcome::Done(*action),
        Err(e) => Outcome::Failed(e),
    }
}

/// `--empty` in `home`: what each entry named in `only` (default: all)
/// would do, and the token of that plan. With `confirm`, a token that must
/// be that plan's; then each entry's plan is carried out.
fn empty_in(home: &Home, confirm: Option<&str>, only: &[String]) -> Result<(Vec<Row>, String)> {
    let all = entries(home)?;
    if let Some(unknown) = only
        .iter()
        .find(|n| !all.iter().any(|(name, _)| name == *n))
    {
        bail!("{unknown} is no entry of the trash (kitchn dishwash --empty lists them)");
    }
    let mut rows = Vec::with_capacity(all.len());
    for (name, parsed) in all {
        if !(only.is_empty() || only.contains(&name)) {
            continue;
        }
        rows.push(match parsed {
            Ok(entry) => plan_entry(home, &name, &entry, None),
            Err(why) => {
                let path = trash_dir(home).join(&name);
                let mut row = Row::new(&name, &path, None, Subject::Unreadable);
                row.outcome = Outcome::Kept(Stay::Manifest(why));
                row
            }
        });
    }
    let planned = token(&rows)?;
    if let Some(given) = confirm {
        if given != planned {
            bail!(
                "the trash is not as the preview with token {given} showed it; nothing was deleted. Preview it again: kitchn dishwash --empty{}",
                show::words(only)
            );
        }
        for row in &mut rows {
            row.outcome = run_entry(home, row);
        }
    }
    if only.is_empty() {
        show::remember(home, show::Kind::Empty, &rows);
    }
    Ok((rows, planned))
}

/// `kitchn dishwash --empty [--confirm=<token>] [<entry>…]`.
///
/// # Errors
/// When the house cannot be read or locked, an entry named is unknown, the
/// token is not the preview's, or recording a removal failed.
pub fn empty(confirm: Option<&str>, only: &[String]) -> Result<()> {
    let home = Home::from_env()?;
    if confirm == Some("") {
        bail!(
            "--empty --confirm needs the token its preview printed: kitchn dishwash --empty{}",
            show::words(only)
        );
    }
    let (rows, planned) = empty_in(&home, confirm, only)?;
    print!(
        "{}",
        show::render(
            &crate::human::Look::stdout(),
            show::Kind::Empty,
            &rows,
            confirm.is_some(),
            &planned
        )
    );
    show::failed(&rows)
}

/// The newest emptied entry `id` can restore, as its task or a peer.
pub(super) fn latest_emptied(home: &Home, id: &TaskId) -> Option<(String, TrashEntry)> {
    std::fs::read_dir(emptied_dir(home))
        .ok()?
        .filter_map(std::result::Result::ok)
        .filter_map(|item| {
            let name = item
                .file_name()
                .to_str()?
                .strip_suffix(".json")
                .filter(|n| !n.starts_with('.'))?
                .to_owned();
            let text = std::fs::read_to_string(item.path()).ok()?;
            let entry: TrashEntry = serde_json::from_str(&text).ok()?;
            let belongs =
                entry.task == id.as_str() || entry.with.iter().any(|w| w.task == id.as_str());
            (belongs && invalid(home, &name, &entry).is_none()).then_some((name, entry))
        })
        .max_by_key(|(n, e)| order_key(n, e))
}

/// `--restore` of an emptied entry: its worktree made again at its old
/// path, from its branch when that still exists, else detached at the
/// commit recorded when it was emptied;
/// then its tasks opened again, protected, and the emptied manifest
/// removed. A path that is taken is refused, never adopted.
pub(super) fn recreate(
    home: &Home,
    name: &str,
    entry: &TrashEntry,
) -> Result<(PathBuf, Vec<TaskId>)> {
    let primary = TaskId::new(&entry.task)?;
    let main = home.load(&primary)?;
    let names_it = main.extra_str("trash_path").as_deref() == entry.path.to_str();
    if !names_it {
        bail!(
            "{primary}'s record no longer names {} (the id was used again); check its commit out by hand: git -C {} worktree add --detach <free-path> {}",
            entry.path.display(),
            entry.repo.display(),
            entry.pin
        );
    }
    if !main
        .worktree
        .as_deref()
        .is_some_and(|wt| same_path(wt, &entry.worktree))
    {
        bail!(
            "{} is not {primary}'s recorded worktree; check its commit out by hand from {}",
            entry.worktree.display(),
            entry.pin
        );
    }
    let to = entry
        .worktree
        .to_str()
        .context("worktree path is not UTF-8")?;
    // Only into the path kitchn recorded, and only while nothing is there:
    // an existing checkout is never adopted.
    match std::fs::symlink_metadata(&entry.worktree) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Ok(_) => bail!(
            "{} is taken; check the commit out elsewhere: git -C {} worktree add --detach <free-path> {}",
            entry.worktree.display(),
            entry.repo.display(),
            entry.checkout.head
        ),
        Err(e) => bail!("reading {}: {e}", entry.worktree.display()),
    }
    let mut branch = None;
    if let Some(full) = entry.checkout.branch.as_deref() {
        let tip = ref_value(&entry.repo, full)
            .map_err(|keep| anyhow::anyhow!("looking up {full}: {keep}"))?;
        if tip.is_some() {
            branch = full.strip_prefix("refs/heads/");
        }
    }
    let args: Vec<&str> = if let Some(b) = branch {
        vec!["worktree", "add", to, b]
    } else {
        // The commit recorded when it was emptied, not wherever the pin
        // points now.
        let commit = format!("{}^{{commit}}", entry.checkout.head);
        crate::repo::run("git", &["cat-file", "-e", &commit], Some(&entry.repo)).with_context(
            || {
                format!(
                    "{} is gone from {}",
                    entry.checkout.head,
                    entry.repo.display()
                )
            },
        )?;
        vec!["worktree", "add", "--detach", to, &entry.checkout.head]
    };
    crate::repo::run("git", &args, Some(&entry.repo))
        .with_context(|| format!("checking {primary}'s work out again"))?;
    let opened = reopen_all(home, entry, main, names_it, &now_utc())?;
    let manifest = emptied_dir(home).join(format!("{name}.json"));
    std::fs::remove_file(&manifest).with_context(|| format!("removing {}", manifest.display()))?;
    Ok((entry.worktree.clone(), opened))
}

#[cfg(test)]
#[path = "empty_tests.rs"]
mod tests;
