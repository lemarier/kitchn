//! `kitchn dishwash --trim`: build output deleted with the tools' own
//! commands, from trash entries and from the worktrees only released,
//! unprotected tasks name (never an open or a protected task's: the owner's
//! decision, Q40), keeping the checkout so `--restore` still works.
//!
//! In each such worktree it runs `cargo clean --target-dir <dir>` in every
//! folder that holds a tracked `Cargo.toml` and a `target/`, where `<dir>`
//! is the target folder `cargo metadata` names there, resolved; and it
//! removes each `node_modules/` that sits next to a tracked lockfile and
//! holds no tracked file. Every path is resolved and must be a real one
//! inside the checkout, no symlink, or the worktree is kept. Nothing else is
//! deleted. The token covers each path, its real path, and the
//! environment cargo reads.
//!
//! A worktree outside the trash needs positive records: its task released
//! and unprotected, the checkout it left recorded (git dir, branch, HEAD) and
//! the same now, and Git listing it in the task's repository. A trash entry
//! needs the records `--empty` needs. `--confirm=<token>` binds to the
//! preview, as for `--empty`; the commands are safe to run again, so a run
//! cut short is finished by the next one.

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use kitchn_core::{Home, TaskMeta};

use super::{
    Action, Assessed, Outcome, Row, Stay, Subject, ToolError, listed, show, size_of, status, token,
    tool, trash_place, trash_record,
};
use crate::dishwash::{
    CHECKOUT, Inventory, Keep, TrashEntry, checkout_of, entries, git_ok, not_its_checkout, present,
    trash_dir, used,
};

/// The lockfiles that make a `node_modules/` next to them rebuildable.
const LOCKFILES: [&str; 4] = [
    "package-lock.json",
    "npm-shrinkwrap.json",
    "pnpm-lock.yaml",
    "yarn.lock",
];

/// A worktree `--trim` may touch.
#[derive(Debug, Clone)]
pub(in crate::dishwash) enum Target {
    /// A trash entry.
    Trash {
        /// Its name.
        name: String,
        /// Its manifest.
        entry: TrashEntry,
    },
    /// A worktree on disk that only released, unprotected tasks name.
    Leftover(TaskMeta),
}

impl Target {
    fn name(&self) -> String {
        match self {
            Self::Trash { name, .. } => name.clone(),
            Self::Leftover(m) => m.id.to_string(),
        }
    }

    fn path(&self) -> PathBuf {
        match self {
            Self::Trash { entry, .. } => entry.path.clone(),
            Self::Leftover(m) => m.worktree.clone().unwrap_or_default(),
        }
    }

    fn trashed_at(&self) -> Option<&str> {
        match self {
            Self::Trash { entry, .. } => Some(&entry.trashed_at),
            Self::Leftover(_) => None,
        }
    }

    /// Whether `name` (an entry name or a task id) names it.
    fn named(&self, name: &str) -> bool {
        match self {
            Self::Trash { name: n, entry } => n == name || entry.task == name,
            Self::Leftover(m) => m.id.as_str() == name,
        }
    }

    /// What binds a confirmation to it.
    pub(in crate::dishwash) fn fingerprint(&self) -> String {
        match self {
            Self::Trash { name, entry } => format!(
                "trash {name} {}",
                serde_json::to_string(entry).unwrap_or_default()
            ),
            Self::Leftover(m) => format!(
                "worktree {} {:?} {:?} {:?}",
                m.id,
                m.worktree,
                m.released_at,
                m.extra.get(CHECKOUT)
            ),
        }
    }
}

/// The worktrees `--trim` may touch, and the trash entries whose manifest
/// cannot be read (kept). Every trash entry, and each worktree still on
/// disk that only released, unprotected tasks name.
fn trimmable(home: &Home) -> Result<(Vec<Target>, Vec<Row>)> {
    let mut targets = Vec::new();
    let mut kept = Vec::new();
    for (name, parsed) in entries(home)? {
        match parsed {
            Ok(entry) => targets.push(Target::Trash { name, entry }),
            Err(why) => {
                let path = trash_dir(home).join(&name);
                let mut row = Row::new(&name, &path, None, Subject::Unreadable);
                row.outcome = Outcome::Kept(Stay::Manifest(why));
                kept.push(row);
            }
        }
    }
    // The inventory's users are the open and the protected tasks.
    let (users, mut released) = Inventory::scan(home)?;
    released.sort_by(|a, b| a.id.as_str().cmp(b.id.as_str()));
    let mut seen: Vec<PathBuf> = Vec::new();
    for m in released {
        let Some(wt) = m.worktree.clone() else {
            continue;
        };
        let leftover = m.released_at.is_some()
            && m.extra_str("protected_at").is_none()
            && matches!(present(&wt), Ok(true))
            && matches!(users.user_of(&wt, None), Ok(None))
            && !seen.iter().any(|s| users.same_or_unsure(s, &wt));
        if leftover {
            seen.push(wt);
            targets.push(Target::Leftover(m));
        }
    }
    Ok((targets, kept))
}

/// Where a target's checkout is, from positive records only.
fn place(home: &Home, target: &Target) -> std::result::Result<PathBuf, Stay> {
    match target {
        Target::Trash { name, entry } => {
            trash_record(home, name, entry)?;
            trash_place(home, entry)?;
            Ok(entry.path.clone())
        }
        Target::Leftover(planned) => {
            let m = home
                .load(&planned.id)
                .map_err(|e| Stay::Check(Keep::Unreadable(e.to_string())))?;
            if m.released_at.is_none() {
                return Err(Stay::NotReleased);
            }
            if m.extra_str("protected_at").is_some() {
                return Err(Stay::Check(Keep::Protected));
            }
            if m.worktree != planned.worktree {
                return Err(Stay::Moved);
            }
            let wt = m.worktree.clone().unwrap_or_default();
            let meta = std::fs::symlink_metadata(&wt)
                .map_err(|e| Stay::Outside(format!("reading {}: {e}", wt.display())))?;
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(Stay::Outside(format!("{} is not a folder", wt.display())));
            }
            if !listed(&m.root, &wt)? {
                return Err(Stay::Unlisted);
            }
            let now = checkout_of(&wt).map_err(Stay::Check)?;
            // A released record must say which checkout it left, and it
            // must be this one.
            if let Some(keep) = not_its_checkout(&m, &now) {
                return Err(Stay::Check(keep));
            }
            // An unreadable record anywhere could be a task sharing it.
            if let Some(keep) = used(home, &wt) {
                return Err(Stay::Check(keep));
            }
            Ok(wt)
        }
    }
}

/// The folder of a tracked file, relative (`.` for the top).
fn folder_of(file: &str) -> String {
    match file.rsplit_once('/') {
        Some((dir, _)) => dir.to_owned(),
        None => ".".to_owned(),
    }
}

/// `rel` under the checkout `at` (resolved as `root`), when every part of
/// it is a real entry, no symlink, and its real path is inside the
/// checkout: `Some(true)` for a folder, `Some(false)` for a file, `None`
/// when it is not there. Anything else is refused.
fn inside(at: &Path, root: &Path, rel: &str) -> std::result::Result<Option<bool>, Stay> {
    let mut here = at.to_path_buf();
    for part in Path::new(rel).components() {
        let std::path::Component::Normal(part) = part else {
            if matches!(part, std::path::Component::CurDir) {
                continue;
            }
            return Err(Stay::Outside(format!("{rel} is not a plain path")));
        };
        here.push(part);
        match std::fs::symlink_metadata(&here) {
            Ok(m) if m.file_type().is_symlink() => {
                return Err(Stay::Outside(format!("{} is a symlink", here.display())));
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(Stay::Outside(format!("reading {}: {e}", here.display()))),
        }
    }
    let resolved = std::fs::canonicalize(&here)
        .map_err(|e| Stay::Outside(format!("resolving {}: {e}", here.display())))?;
    if !resolved.starts_with(root) {
        return Err(Stay::Outside(format!(
            "{} resolves to {}, outside the checkout",
            here.display(),
            resolved.display()
        )));
    }
    Ok(Some(resolved.is_dir()))
}

/// `dir/name`, or `name` at the top.
pub(super) fn joined(dir: &str, name: &str) -> String {
    if dir == "." {
        name.to_owned()
    } else {
        format!("{dir}/{name}")
    }
}

/// The build output `--trim` looks at in the checkout at `at`: the folders
/// with a tracked `Cargo.toml` on disk and a `target/` beside it, and each
/// `node_modules/` next to a tracked lockfile on disk that holds no tracked
/// file. Every path is a real one inside the checkout, or the whole
/// checkout is refused. Relative, sorted.
pub(super) fn candidates(at: &Path) -> std::result::Result<(Vec<String>, Vec<String>), Stay> {
    let root = std::fs::canonicalize(at)
        .map_err(|e| Stay::Outside(format!("resolving {}: {e}", at.display())))?;
    let tracked = git_ok(at, &["ls-files", "-z"]).map_err(Stay::Check)?;
    let mut cargo = Vec::new();
    let mut node = Vec::new();
    for file in tracked.split('\0').filter(|f| !f.is_empty()) {
        let dir = folder_of(file);
        let name = file.rsplit('/').next().unwrap_or(file);
        let wanted = if name == "Cargo.toml" {
            "target"
        } else if LOCKFILES.contains(&name) {
            "node_modules"
        } else {
            continue;
        };
        if inside(at, &root, file)? != Some(false) {
            continue;
        }
        let output = joined(&dir, wanted);
        if inside(at, &root, &output)? != Some(true) {
            continue;
        }
        if wanted == "target" {
            cargo.push(dir);
        } else if git_ok(at, &["ls-files", "-z", "--", &output])
            .map_err(Stay::Check)?
            .is_empty()
        {
            node.push(output);
        }
    }
    cargo.sort();
    cargo.dedup();
    node.sort();
    node.dedup();
    Ok((cargo, node))
}

/// Bytes the build output holds: each `target/` next to a `cargo` folder
/// and each `node_modules/`.
pub(super) fn build_size(at: &Path, cargo: &[String], node: &[String]) -> u64 {
    cargo
        .iter()
        .map(|d| at.join(d).join("target"))
        .chain(node.iter().map(|n| at.join(n)))
        .map(|p| size_of(&p))
        .fold(0, u64::saturating_add)
}

/// The environment cargo reads, as `KEY=value` lines.
fn cargo_env() -> Vec<String> {
    let mut all: Vec<String> = std::env::vars_os()
        .filter_map(|(k, v)| {
            let k = k.into_string().ok()?;
            (k.starts_with("CARGO") || k.starts_with("RUST"))
                .then(|| format!("{k}={}", v.to_string_lossy()))
        })
        .collect();
    all.sort();
    all
}

/// The target folder cargo uses for the manifest in `at/dir`, resolved: a
/// real folder inside the checkout (`root`), or the checkout is refused.
/// `None` when there is nothing there to clean.
fn cargo_target(
    cargo_bin: &Path,
    at: &Path,
    root: &Path,
    dir: &str,
) -> std::result::Result<Option<PathBuf>, Stay> {
    let args = [
        "metadata",
        "--no-deps",
        "--format-version",
        "1",
        "--offline",
    ];
    let out = tool(cargo_bin, &args, &at.join(dir)).map_err(|e| match e {
        ToolError::Refused(said) | ToolError::Unsure(said) => {
            Stay::Refused(format!("cargo metadata in {dir}: {said}"))
        }
    })?;
    let target = serde_json::from_str::<serde_json::Value>(&out)
        .ok()
        .and_then(|v| v.get("target_directory")?.as_str().map(PathBuf::from))
        .ok_or_else(|| Stay::Refused(format!("cargo metadata in {dir} named no target folder")))?;
    match std::fs::symlink_metadata(&target) {
        Ok(m) if m.file_type().is_symlink() => {
            return Err(Stay::Outside(format!(
                "cargo's target folder {} is a symlink",
                target.display()
            )));
        }
        Ok(m) if m.is_dir() => {}
        Ok(_) | Err(_) => return Ok(None),
    }
    let real = std::fs::canonicalize(&target)
        .map_err(|e| Stay::Outside(format!("resolving {}: {e}", target.display())))?;
    if real.starts_with(root) {
        Ok(Some(real))
    } else {
        Err(Stay::Outside(format!(
            "cargo's target folder for {dir} is {}, outside the checkout",
            real.display()
        )))
    }
}

/// Fills `a` with what `--trim` would do in the checkout at `at`; `sizes` are
/// those of an earlier judgment, instead of measuring again.
fn judge_builds(
    cargo_bin: &Path,
    at: &Path,
    sizes: Option<&Assessed>,
    a: &mut Assessed,
) -> std::result::Result<(), Stay> {
    let root = std::fs::canonicalize(at)
        .map_err(|e| Stay::Outside(format!("resolving {}: {e}", at.display())))?;
    let (dirs, node) = candidates(at)?;
    a.rebuildable = match sizes {
        Some(known) => known.rebuildable,
        None => Some(build_size(at, &dirs, &node)),
    };
    for dir in dirs {
        if let Some(target) = cargo_target(cargo_bin, at, &root, &dir)? {
            if a.targets.contains(&target) {
                continue;
            }
            a.paths
                .push(format!("cargo clean in {dir}: {}", target.display()));
            a.cargo.push(dir);
            a.targets.push(target);
        }
    }
    for modules in &node {
        let real = std::fs::canonicalize(at.join(modules))
            .map_err(|e| Stay::Outside(format!("resolving {modules}: {e}")))?;
        a.paths.push(format!("rm {modules}: {}", real.display()));
    }
    a.node = node;
    if !a.cargo.is_empty() {
        a.paths
            .extend(cargo_env().into_iter().map(|e| format!("env {e}")));
    }
    a.status = status(at)?;
    Ok(())
}

/// A checkout's build output, as `--trim` judges it: what its tools would
/// clean and how much it holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Build {
    /// Bytes of build output.
    pub bytes: u64,
    /// The judgment the commands come from.
    assessed: Assessed,
}

impl Build {
    /// Whether `other` would run the same commands on the same paths, in a
    /// checkout with the same status: what was judged is still what is
    /// there.
    #[must_use]
    pub fn same_plan(&self, other: &Self) -> bool {
        let (a, b) = (&self.assessed, &other.assessed);
        a.cargo == b.cargo
            && a.node == b.node
            && a.targets == b.targets
            && a.paths == b.paths
            && a.status == b.status
    }

    /// Nothing for the tools to clean.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.assessed.cargo.is_empty() && self.assessed.node.is_empty()
    }
}

/// The build output of the checkout at `at`, judged as `--trim` judges a
/// trash entry's: `cargo clean` with `cargo_bin` where a tracked
/// `Cargo.toml` has a `target/`, and each `node_modules/` next to a
/// tracked lockfile. An error says why the checkout is left alone.
pub fn build_output(cargo_bin: &Path, at: &Path) -> std::result::Result<Build, Stay> {
    let mut assessed = Assessed::default();
    judge_builds(cargo_bin, at, None, &mut assessed)?;
    Ok(Build {
        bytes: assessed.rebuildable.unwrap_or(0),
        assessed,
    })
}

/// Cleans `build` out of the checkout at `at` with the tools' own
/// commands; an error says what was done before what stopped it.
pub fn trim_build(cargo_bin: &Path, at: &Path, build: &Build) -> std::result::Result<(), String> {
    match clean_out(cargo_bin, at, &build.assessed) {
        Outcome::Done(_) => Ok(()),
        Outcome::Kept(why) => Err(why.to_string()),
        Outcome::Partial(why) | Outcome::Failed(why) => Err(why),
        Outcome::Would(_) => Err("nothing was run".to_owned()),
    }
}

/// What a preview plans for one target; `None` when it has no build
/// output. `sizes` as for [`judge_builds`].
fn plan_target(
    home: &Home,
    cargo_bin: &Path,
    target: &Target,
    sizes: Option<&Assessed>,
) -> Option<Row> {
    let mut row = Row::new(
        &target.name(),
        &target.path(),
        target.trashed_at(),
        Subject::Target(target.clone()),
    );
    let mut a = Assessed::default();
    let judged = place(home, target).and_then(|at| judge_builds(cargo_bin, &at, sizes, &mut a));
    row.outcome = match judged {
        Err(why) => Outcome::Kept(why),
        Ok(()) if a.cargo.is_empty() && a.node.is_empty() => return None,
        Ok(()) => Outcome::Would(Action::Trim),
    };
    row.assessed = a;
    Some(row)
}

/// What was done before `why` stopped the rest.
fn partly(done: &[String], why: &str) -> Outcome {
    if done.is_empty() {
        Outcome::Failed(why.to_owned())
    } else {
        Outcome::Partial(format!("{} done, then {why}", done.join(", ")))
    }
}

/// Carries out what a row's preview planned, after its token matched.
fn run_target(home: &Home, cargo_bin: &Path, row: &Row) -> Outcome {
    let (Subject::Target(target), Outcome::Would(Action::Trim)) = (&row.subject, &row.outcome)
    else {
        return row.outcome.clone();
    };
    // Judged again right before its own commands, not only with the batch.
    let same = |sizes| {
        plan_target(home, cargo_bin, target, sizes).map(|r| r.fingerprint())
            == Some(row.fingerprint())
    };
    let changed = || Outcome::Kept(Stay::Check(Keep::Changed("the worktree")));
    // Measured with no lock, which answers wait for: that can take long.
    if !same(None) {
        return changed();
    }
    // Under it, no agent starts in the worktree before the cleaning ends.
    let _house = match home.lock() {
        Ok(held) => held,
        Err(e) => return Outcome::Kept(Stay::Check(Keep::Unknown(e.to_string()))),
    };
    if !same(Some(&row.assessed)) {
        return changed();
    }
    clean_out(cargo_bin, &row.path, &row.assessed)
}

/// Runs what `a` judged for the checkout at `at`: `cargo clean` in each
/// of its folders, then each `node_modules/` removed.
fn clean_out(cargo_bin: &Path, at: &Path, a: &Assessed) -> Outcome {
    let mut done = Vec::new();
    for (dir, target) in a.cargo.iter().zip(&a.targets) {
        let Some(target) = target.to_str() else {
            return partly(&done, &format!("{} is not UTF-8", target.display()));
        };
        match tool(cargo_bin, &["clean", "--target-dir", target], &at.join(dir)) {
            Ok(_) => done.push(format!("cargo clean in {dir}")),
            Err(ToolError::Refused(said)) if done.is_empty() => {
                return Outcome::Kept(Stay::Refused(format!("cargo clean in {dir}: {said}")));
            }
            Err(ToolError::Refused(why) | ToolError::Unsure(why)) => {
                return partly(&done, &format!("cargo clean in {dir}: {why}"));
            }
        }
    }
    for modules in &a.node {
        match std::fs::remove_dir_all(at.join(modules)) {
            Ok(()) => done.push(format!("rm {modules}")),
            Err(e) => return partly(&done, &format!("removing {modules}: {e}")),
        }
    }
    Outcome::Done(Action::Trim)
}

/// `--trim` in `home`: what each target named in `only` (default: all)
/// would delete, and the token of that plan. With `confirm`, a token that
/// must be that plan's; then each plan is carried out with `cargo_bin`.
/// Targets with no build output are left out.
pub(in crate::dishwash) fn trim_in(
    home: &Home,
    cargo_bin: &Path,
    confirm: Option<&str>,
    only: &[String],
) -> Result<(Vec<Row>, String)> {
    let (targets, unreadable) = trimmable(home)?;
    if let Some(unknown) = only
        .iter()
        .find(|n| !targets.iter().any(|t| t.named(n)) && !unreadable.iter().any(|r| r.name == **n))
    {
        bail!(
            "{unknown} is no trash entry or released task's worktree (kitchn dishwash --trim lists them)"
        );
    }
    let picked = |name: &str| only.is_empty() || only.iter().any(|n| n == name);
    let mut rows: Vec<Row> = unreadable.into_iter().filter(|r| picked(&r.name)).collect();
    rows.extend(
        targets
            .iter()
            .filter(|t| only.is_empty() || only.iter().any(|n| t.named(n)))
            .filter_map(|t| plan_target(home, cargo_bin, t, None)),
    );
    let planned = token(&rows)?;
    if let Some(given) = confirm {
        if given != planned {
            bail!(
                "the worktrees are not as the preview with token {given} showed them; nothing was deleted. Preview them again: kitchn dishwash --trim{}",
                show::words(only)
            );
        }
        for row in &mut rows {
            row.outcome = run_target(home, cargo_bin, row);
        }
    }
    if only.is_empty() {
        show::remember(home, show::Kind::Trim, &rows);
    }
    Ok((rows, planned))
}

/// `kitchn dishwash --trim [--confirm=<token>] [<entry or task>…]`.
///
/// # Errors
/// When the house cannot be read or locked, a name is unknown, the token is
/// not the preview's, or removing a `node_modules/` failed midway.
pub fn trim(confirm: Option<&str>, only: &[String]) -> Result<()> {
    let home = Home::from_env()?;
    if confirm == Some("") {
        bail!(
            "--trim --confirm needs the token its preview printed: kitchn dishwash --trim{}",
            show::words(only)
        );
    }
    let (rows, planned) = trim_in(&home, Path::new("cargo"), confirm, only)?;
    print!(
        "{}",
        show::render(
            &crate::human::Look::stdout(),
            show::Kind::Trim,
            &rows,
            confirm.is_some(),
            &planned
        )
    );
    show::failed(&rows)
}

/// [`run_target`] for the tests.
#[cfg(test)]
pub(super) fn run_target_for_test(home: &Home, cargo_bin: &Path, row: &Row) -> Outcome {
    run_target(home, cargo_bin, row)
}
