//! Warm builds: a new worktree's `target/` starts as a copy-on-write clone of
//! a warm one, so its first build compiles what changed instead of the whole
//! workspace.
//!
//! The source is the warm target nearest the worktree's commit, counted in
//! commits either way: the repository's kept seed (`kitchn warm keep`, under
//! [`kitchn_core::Config::warm_dir`] as `<project>/<repo>/`) or the worktree
//! of a settled task of the same repository. A target a build holds (Cargo's
//! lock) is passed over. The clone is a clone or nothing: where the file
//! system cannot clone (`clonefile` on APFS, `FICLONE` on Linux) the worktree
//! builds cold, never from a copy and never from hard links into another
//! worktree's files.
//!
//! Cargo takes a workspace crate as fresh when no source file is newer than
//! its last build, and a fresh checkout's files are all newer. So each
//! tracked file whose content is the source's (the same blob, unmodified on
//! both sides) takes the source's mtime; any other file keeps its own and
//! Cargo rebuilds what reads it. Mtimes are set only until the launch goes
//! on (`until`), before the worktree's agent can edit a file.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, File, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use kitchn_core::{ActivityKind, Config, FileLock, Home, TaskId};
use serde::{Deserialize, Serialize};

use crate::repo::{probe, run};

/// How long a launch waits for its worktree's seed before it goes on. A
/// seed still cloning then finishes in the background, without mtimes.
pub const WAIT: Duration = Duration::from_secs(15);

/// A worktree's build output.
const TARGET: &str = "target";

/// A kept seed's record of the files its target was built from.
const SOURCES: &str = "sources.json";

/// Clones being made in a worktree start with this, out of Git's sight.
const STAGING: &str = ".kitchn-warm-";

/// Cargo's locks in each profile folder; a build holds them exclusively.
const CARGO_LOCKS: [&str; 3] = [".cargo-lock", ".cargo-build-lock", ".cargo-artifact-lock"];

/// What a file holds and its mtime, as Cargo sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Stamp {
    /// Its Git blob id.
    blob: String,
    /// Its mtime, in nanoseconds since the epoch.
    mtime_ns: u64,
}

/// A checkout's regular tracked files that match its index, by path.
type Files = BTreeMap<String, Stamp>;

/// A kept seed's `sources.json`.
#[derive(Debug, Serialize, Deserialize)]
struct Kept {
    /// The commit its target was built at.
    commit: String,
    /// The files it was built from.
    files: Files,
}

/// Where a warm target is.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Origin {
    /// A repository's kept seed folder.
    Kept(PathBuf),
    /// A settled task's worktree.
    Worktree(PathBuf),
}

/// A warm target and the commit it was built at.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Source {
    origin: Origin,
    commit: String,
}

impl Source {
    fn folder(&self) -> &Path {
        match &self.origin {
            Origin::Kept(p) | Origin::Worktree(p) => p,
        }
    }

    fn target(&self) -> PathBuf {
        self.folder().join(TARGET)
    }

    /// The files its target was built from.
    fn files(&self) -> Result<Files> {
        match &self.origin {
            Origin::Kept(slot) => {
                let path = slot.join(SOURCES);
                let text = fs::read_to_string(&path)
                    .with_context(|| format!("reading {}", path.display()))?;
                let kept: Kept = serde_json::from_str(&text)
                    .with_context(|| format!("reading {}", path.display()))?;
                Ok(kept.files)
            }
            Origin::Worktree(wt) => files(wt),
        }
    }

    /// Shared hold on it, so no build changes it while it is read: `None`
    /// when one is running.
    fn hold(&self) -> Result<Option<Vec<FileLock>>> {
        match &self.origin {
            Origin::Kept(slot) => Ok(slot_lock(slot, Lock::Shared)?.map(|f| vec![f])),
            Origin::Worktree(_) => hold_target(&self.target()),
        }
    }
}

/// What seeding a worktree did.
#[derive(Debug)]
#[must_use]
pub enum Seeded {
    /// Its target is a clone of `from`'s, `commits` commits away; `synced`
    /// of its files took the source's mtimes.
    Cloned {
        from: PathBuf,
        commits: u32,
        synced: usize,
    },
    /// Nothing was changed.
    Skipped(Skip),
}

/// Why a worktree was not seeded.
#[derive(Debug)]
pub enum Skip {
    /// It has a `target/` already (a clone of a whole checkout, or a build).
    HasTarget,
    /// No warm target of its repository.
    NoSource,
    /// Builds hold every warm target.
    Busy,
    /// The file system would not clone; nothing is copied instead.
    CannotClone(io::Error),
    /// A `target/` appeared while the clone was made: the clone is dropped.
    Lost,
}

impl fmt::Display for Seeded {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cloned {
                from,
                commits,
                synced,
            } => write!(
                f,
                "build output cloned from {} ({commits} commits away, {synced} files current)",
                from.display()
            ),
            Self::Skipped(Skip::HasTarget) => f.write_str("it has build output already"),
            Self::Skipped(Skip::NoSource) => f.write_str("no warm build output to clone"),
            Self::Skipped(Skip::Busy) => f.write_str("every warm build output is being built"),
            Self::Skipped(Skip::CannotClone(e)) => {
                write!(
                    f,
                    "the file system cannot clone build output ({e}): it builds cold"
                )
            }
            Self::Skipped(Skip::Lost) => f.write_str("a build started first: it builds cold"),
        }
    }
}

/// The kept seed folder of the repository whose main checkout is `main`.
#[must_use]
pub fn slot(home: &Home, config: &Config, main: &Path) -> PathBuf {
    let project = crate::workspace::project_of(home, main);
    let repo = main
        .file_name()
        .map_or_else(|| "repo".into(), |n| n.to_string_lossy().into_owned());
    config.warm_dir(home).join(project).join(repo)
}

#[derive(Debug, Clone, Copy)]
enum Lock {
    Shared,
    Exclusive,
}

/// A hold on a kept seed folder's lock file (beside it): `None` when the
/// other kind is held.
fn slot_lock(slot: &Path, kind: Lock) -> Result<Option<FileLock>> {
    let mut path = slot.as_os_str().to_owned();
    path.push(".lock");
    let path = PathBuf::from(path);
    if let Some(dir) = path.parent() {
        kitchn_core::private::create_dir_all(dir)
            .with_context(|| format!("creating {}", dir.display()))?;
    }
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("opening {}", path.display()))?;
    let held = match kind {
        Lock::Shared => file.try_lock_shared(),
        Lock::Exclusive => file.try_lock(),
    };
    match held {
        Ok(()) => Ok(Some(FileLock::of(file))),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => {
            Err(e).with_context(|| format!("locking {}", path.display()))
        }
    }
}

/// Shared holds on every Cargo lock in `target`'s profile folders: `None`
/// when a build holds one.
fn hold_target(target: &Path) -> Result<Option<Vec<FileLock>>> {
    let mut held = Vec::new();
    let profiles = fs::read_dir(target).with_context(|| format!("reading {}", target.display()))?;
    for profile in profiles.filter_map(std::result::Result::ok) {
        for name in CARGO_LOCKS {
            let path = profile.path().join(name);
            if !path.is_file() {
                continue;
            }
            let file = File::open(&path).with_context(|| format!("opening {}", path.display()))?;
            match file.try_lock_shared() {
                Ok(()) => held.push(FileLock::of(file)),
                Err(TryLockError::WouldBlock) => return Ok(None),
                Err(TryLockError::Error(e)) => {
                    return Err(e).with_context(|| format!("locking {}", path.display()));
                }
            }
        }
    }
    Ok(Some(held))
}

fn mtime_ns(meta: &fs::Metadata) -> Option<u64> {
    let since = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    u64::try_from(since.as_nanos()).ok()
}

/// `checkout`'s regular tracked files whose content is what its index holds:
/// a file modified since, a link, a conflict or a name Git cannot give as
/// UTF-8 is left out.
fn files(checkout: &Path) -> Result<Files> {
    let listed = run("git", &["ls-files", "-s", "-z"], Some(checkout))?;
    let modified = run("git", &["diff", "--name-only", "-z"], Some(checkout))?;
    let modified: BTreeSet<&str> = modified.split('\0').collect();
    let mut out = Files::new();
    for entry in listed.split('\0') {
        // `<mode> <blob> <stage>\t<path>`
        let Some((head, path)) = entry.split_once('\t') else {
            continue;
        };
        let mut fields = head.split(' ');
        let (Some(mode), Some(blob), Some("0")) = (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if !matches!(mode, "100644" | "100755")
            || path.contains(char::REPLACEMENT_CHARACTER)
            || modified.contains(path)
        {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(checkout.join(path)) else {
            continue;
        };
        if let Some(mtime_ns) = mtime_ns(&meta).filter(|_| meta.is_file()) {
            out.insert(
                path.to_owned(),
                Stamp {
                    blob: blob.to_owned(),
                    mtime_ns,
                },
            );
        }
    }
    Ok(out)
}

fn same_dir(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// The worktree at `path`'s commit as a source.
fn worktree_source(path: &Path) -> Option<Source> {
    let head = probe("git", &["rev-parse", "HEAD"], Some(path))?;
    Some(Source {
        origin: Origin::Worktree(path.to_path_buf()),
        commit: head.trim().to_owned(),
    })
}

/// The warm targets of the repository whose main checkout is `main`, other
/// than `worktree`'s: its kept seed in `slot`, its project's `warmTarget`
/// worktree (which the disk pass never trims), and its settled tasks'
/// worktrees. Never another working task's.
fn candidates(
    home: &Home,
    main: &Path,
    worktree: &Path,
    slot: &Path,
    warm: Option<&Path>,
) -> Vec<Source> {
    let mut out = Vec::new();
    let kept = fs::read_to_string(slot.join(SOURCES))
        .ok()
        .and_then(|t| serde_json::from_str::<Kept>(&t).ok());
    if let Some(kept) = kept.filter(|_| slot.join(TARGET).is_dir()) {
        out.push(Source {
            origin: Origin::Kept(slot.to_path_buf()),
            commit: kept.commit,
        });
    }
    let warm = warm.filter(|w| {
        w.join(TARGET).is_dir()
            && !same_dir(w, worktree)
            && same_dir(&crate::workspace::main_checkout(w), main)
    });
    out.extend(warm.and_then(worktree_source));
    for id in home.task_ids().unwrap_or_default() {
        let Ok(meta) = home.load(&id) else {
            continue;
        };
        let Some(wt) = meta.worktree.as_deref() else {
            continue;
        };
        if !crate::lane::record_settles(&meta)
            || !wt.join(TARGET).is_dir()
            || !same_dir(&meta.root, main)
            || same_dir(wt, worktree)
            || warm.is_some_and(|w| same_dir(w, wt))
        {
            continue;
        }
        out.extend(worktree_source(wt));
    }
    out
}

/// `sources` that `main` knows the commit of, nearest `base` first (commits
/// on either side), a kept seed before a worktree at the same distance.
fn ranked(main: &Path, base: &str, sources: Vec<Source>) -> Vec<(u32, Source)> {
    let mut ranked: Vec<(u32, Source)> = sources
        .into_iter()
        .filter_map(|s| {
            let range = format!("{}...{base}", s.commit);
            let count = probe("git", &["rev-list", "--count", &range], Some(main))?;
            Some((count.trim().parse().ok()?, s))
        })
        .collect();
    ranked.sort_by_key(|(n, s)| (*n, !matches!(s.origin, Origin::Kept(_))));
    ranked
}

fn time_of(ns: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_nanos(ns)
}

/// A file whose mtime a seed set: what it was, and what it was set to.
struct Stamped {
    path: PathBuf,
    was: SystemTime,
    set: SystemTime,
}

/// Gives each of `worktree`'s files whose content is the source's the
/// source's mtime, until `until`: the files it set.
fn sync_mtimes(worktree: &Path, source: &Files, until: SystemTime) -> Result<Vec<Stamped>> {
    let mut stamped = Vec::new();
    for (path, mine) in files(worktree)? {
        if SystemTime::now() >= until {
            break;
        }
        let Some(theirs) = source.get(&path).filter(|t| t.blob == mine.blob) else {
            continue;
        };
        let path = worktree.join(&path);
        let set = time_of(theirs.mtime_ns);
        // A file it cannot open or stamp keeps its mtime: Cargo rebuilds
        // from it, which is only slower.
        if File::open(&path).and_then(|f| f.set_modified(set)).is_ok() {
            stamped.push(Stamped {
                path,
                was: time_of(mine.mtime_ns),
                set,
            });
        }
    }
    Ok(stamped)
}

/// Gives back the mtimes `stamped` set, when no clone came of them; a file
/// changed since (its mtime is no longer the one set) is left as it is.
fn unsync(stamped: &[Stamped]) {
    for s in stamped {
        if let Ok(f) = File::open(&s.path)
            && f.metadata()
                .and_then(|m| m.modified())
                .is_ok_and(|m| m == s.set)
        {
            // Cargo then sees it as new: only slower.
            let _ = f.set_modified(s.was);
        }
    }
}

/// A fresh name for a clone being made in `dir`.
fn staging(dir: &Path) -> PathBuf {
    dir.join(format!("{STAGING}{}", uuid::Uuid::new_v4().simple()))
}

/// Removes a clone that will not be used. Build output only: a failure
/// leaves a folder Git ignores, and is not the caller's failure.
fn drop_clone(path: &Path) {
    let removed = match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(e) => Err(e),
    };
    if let Err(e) = removed
        && e.kind() != io::ErrorKind::NotFound
    {
        crate::human::warn(&format!("could not remove {}: {e}", path.display()));
    }
}

/// Seeds `worktree`'s `target/` from the warm target nearest its commit,
/// with `clone` (a copy-on-write clone of a folder, which fails rather than
/// copy), and sets its files' mtimes until `until`.
///
/// # Errors
/// When `worktree`'s files cannot be listed or the settings cannot be read.
pub fn seed(
    home: &Home,
    worktree: &Path,
    until: SystemTime,
    clone: impl Fn(&Path, &Path) -> io::Result<()>,
) -> Result<Seeded> {
    let target = worktree.join(TARGET);
    if fs::symlink_metadata(&target).is_ok() {
        return Ok(Seeded::Skipped(Skip::HasTarget));
    }
    let main = crate::workspace::main_checkout(worktree);
    let config = Config::load(home)?;
    let base = run("git", &["rev-parse", "HEAD"], Some(worktree))?;
    let project = crate::workspace::project_of(home, &main);
    let warm = config
        .projects
        .get(&project)
        .and_then(|p| p.warm_target.as_deref());
    let sources = candidates(home, &main, worktree, &slot(home, &config, &main), warm);
    let ranked = ranked(&main, base.trim(), sources);
    if ranked.is_empty() {
        return Ok(Seeded::Skipped(Skip::NoSource));
    }
    crate::repo::exclude_add(worktree, &format!("/{STAGING}*"))?;
    let mut skip = Skip::Busy;
    for (commits, source) in ranked {
        // Held until the clone is made: no build changes it meanwhile.
        let Ok(Some(_held)) = source.hold() else {
            continue;
        };
        let Ok(theirs) = source.files() else {
            continue;
        };
        if fs::symlink_metadata(&target).is_ok() {
            return Ok(Seeded::Skipped(Skip::Lost));
        }
        // Before the clone, which can outlast the launch's wait: no mtime is
        // set once the agent may edit. Undone if no clone comes of it, so
        // the next source starts from the checkout's own.
        let stamped = sync_mtimes(worktree, &theirs, until)?;
        let tmp = staging(worktree);
        if let Err(e) = clone(&source.target(), &tmp) {
            drop_clone(&tmp);
            unsync(&stamped);
            // Another source may be on a volume it can clone from.
            skip = Skip::CannotClone(e);
            continue;
        }
        // Onto a folder a build made meanwhile, the rename fails.
        if fs::symlink_metadata(&target).is_ok() || fs::rename(&tmp, &target).is_err() {
            drop_clone(&tmp);
            unsync(&stamped);
            return Ok(Seeded::Skipped(Skip::Lost));
        }
        return Ok(Seeded::Cloned {
            from: source.folder().to_path_buf(),
            commits,
            synced: stamped.len(),
        });
    }
    Ok(Seeded::Skipped(skip))
}

/// Keeps a clone of `worktree`'s build output as its repository's seed,
/// with the files it was built from, replacing the one kept before. The
/// worktree keeps its own.
///
/// # Errors
/// When it has no build output, a build or a seed holds it or the kept
/// seed, or the file system cannot clone.
pub fn keep(
    home: &Home,
    worktree: &Path,
    clone: impl Fn(&Path, &Path) -> io::Result<()>,
) -> Result<PathBuf> {
    let target = worktree.join(TARGET);
    if !target.is_dir() {
        bail!("{} has no build output ({TARGET}/)", worktree.display());
    }
    let main = crate::workspace::main_checkout(worktree);
    let config = Config::load(home)?;
    let slot = slot(home, &config, &main);
    let Some(_slot) = slot_lock(&slot, Lock::Exclusive)? else {
        bail!(
            "a worktree is being seeded from {}; try again",
            slot.display()
        );
    };
    let Some(_held) = hold_target(&target)? else {
        bail!("a build is running in {}", worktree.display());
    };
    let commit = run("git", &["rev-parse", "HEAD"], Some(worktree))?
        .trim()
        .to_owned();
    let files = files(worktree)?;
    let parent = slot.parent().unwrap_or(&slot);
    let fresh = staging(parent);
    kitchn_core::private::create_dir_all(&fresh)
        .with_context(|| format!("creating {}", fresh.display()))?;
    let made = clone(&target, &fresh.join(TARGET))
        .with_context(|| format!("cloning {} (only a copy-on-write clone)", target.display()))
        .and_then(|()| {
            let text = serde_json::to_string(&Kept { commit, files })?;
            kitchn_core::private::write(fresh.join(SOURCES), text)
                .with_context(|| format!("writing {}", fresh.display()))
        });
    if let Err(e) = made {
        drop_clone(&fresh);
        return Err(e);
    }
    let old = staging(parent);
    if slot.exists() {
        fs::rename(&slot, &old).with_context(|| format!("moving {} aside", slot.display()))?;
    }
    if let Err(e) = fs::rename(&fresh, &slot) {
        drop_clone(&fresh);
        if old.exists() {
            let _ = fs::rename(&old, &slot);
        }
        return Err(e).with_context(|| format!("moving {} in", slot.display()));
    }
    drop_clone(&old);
    Ok(slot)
}

/// Starts seeding `worktree` for `task` in the background (`kitchn warm
/// seed`) and waits up to [`WAIT`] for it, so a quick seed is in place
/// before the agent starts. Never fails the launch.
pub fn start(task: &TaskId, worktree: &Path) {
    use std::os::unix::process::CommandExt;
    let until = SystemTime::now() + WAIT;
    let until_ms = until
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
    let spawned = Command::new(crate::launch::kitchn_exe())
        .args(["warm", "seed", "--task", task.as_str(), "--until-ms"])
        .arg(until_ms.to_string())
        .arg(worktree)
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    let mut child = match spawned {
        Ok(c) => c,
        Err(e) => {
            crate::human::warn(&format!("could not start seeding its build output: {e}"));
            return;
        }
    };
    let deadline = Instant::now() + WAIT;
    while Instant::now() < deadline {
        match child.try_wait() {
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Ok(Some(_)) | Err(_) => return,
        }
    }
}

/// `kitchn warm seed`: seeds `worktree` and notes what it did in `task`'s
/// feed.
///
/// # Errors
/// When kitchn's home or the worktree cannot be read.
pub fn run_seed(worktree: &Path, task: Option<&str>, until_ms: Option<u64>) -> Result<()> {
    let home = Home::from_env()?;
    let until = until_ms.map_or_else(
        || SystemTime::now() + WAIT,
        |ms| time_of(ms.saturating_mul(1_000_000)),
    );
    let meta = task
        .map(TaskId::new)
        .transpose()?
        .and_then(|id| home.load(&id).ok());
    let seeded = match seed(&home, worktree, until, |from, to| {
        reflink_copy::reflink(from, to)
    }) {
        Ok(s) => s,
        Err(e) => {
            if let Some(meta) = &meta {
                let text = format!("could not seed its build output: {e:#}");
                crate::activity::note(&home, meta, ActivityKind::Event, &text);
            }
            return Err(e);
        }
    };
    // Only what changes how its first build goes is worth a line in its feed.
    let noteworthy = match &seeded {
        Seeded::Cloned { .. } | Seeded::Skipped(Skip::Busy | Skip::CannotClone(_) | Skip::Lost) => {
            true
        }
        Seeded::Skipped(Skip::HasTarget | Skip::NoSource) => false,
    };
    if let Some(meta) = meta.filter(|_| noteworthy) {
        crate::activity::note(&home, &meta, ActivityKind::Event, &seeded.to_string());
    }
    println!("{seeded}");
    Ok(())
}

/// `kitchn warm keep`: keeps the build output of the worktree holding `dir`
/// as its repository's seed.
///
/// # Errors
/// As [`keep`].
pub fn run_keep(dir: &Path) -> Result<()> {
    let home = Home::from_env()?;
    let root = run("git", &["rev-parse", "--show-toplevel"], Some(dir))?;
    let slot = keep(&home, Path::new(root.trim()), |from, to| {
        reflink_copy::reflink(from, to)
    })?;
    println!("Kept as the seed: {}", slot.display());
    Ok(())
}

#[cfg(test)]
#[path = "warm_tests.rs"]
mod tests;
