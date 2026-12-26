//! `--empty` and `--trim` on scratch houses and repositories.

use super::trim::trim_in;
use super::*;
use crate::human::Look;
use kitchn_core::{BlockId, RexCli, Role};
use std::collections::BTreeMap;
use std::fs;

fn sh(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.org"])
        .args([
            "-c",
            "init.defaultBranch=main",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "tag.gpgsign=false",
        ])
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap_or_else(|e| unreachable!("{e}"));
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn write(path: &Path, text: &str) {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).unwrap_or_else(|e| unreachable!("{e}"));
    }
    fs::write(path, text).unwrap_or_else(|e| unreachable!("{e}"));
}

fn task_id(s: &str) -> TaskId {
    TaskId::new(s).unwrap_or_else(|e| unreachable!("{e}"))
}

fn s(p: &Path) -> &str {
    p.to_str().unwrap_or("")
}

/// A scratch house: a Rust and npm repository whose cook `r-c1` committed
/// on its branch in a worktree with build output, its work merged into main
/// (no origin) or pushed (with one).
struct House {
    _tmp: tempfile::TempDir,
    dir: PathBuf,
    home: Home,
    root: PathBuf,
    wt: PathBuf,
    /// A fake `cargo` that logs where it ran and removes `./target`.
    cargo: PathBuf,
}

impl House {
    fn new(origin: bool) -> Self {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let dir = fs::canonicalize(tmp.path()).unwrap_or_else(|e| unreachable!("{e}"));
        let root = dir.join("repo");
        fs::create_dir_all(&root).unwrap_or_else(|e| unreachable!("{e}"));
        sh(&root, &["init", "-q"]);
        write(&root.join(".git/info/exclude"), ".kr-report.md\n");
        write(&root.join("Cargo.toml"), "[package]\nname = \"acme\"\n");
        write(&root.join("web/package-lock.json"), "{}\n");
        write(&root.join(".gitignore"), "target/\nnode_modules/\n");
        write(&root.join("a.txt"), "a\n");
        sh(&root, &["add", "."]);
        sh(&root, &["commit", "-qm", "first"]);
        let wt = dir.join("wt");
        sh(&root, &["worktree", "add", "-qb", "cook", s(&wt)]);
        write(&wt.join("b.txt"), "b\n");
        sh(&wt, &["add", "b.txt"]);
        sh(&wt, &["commit", "-qm", "b"]);
        if origin {
            let bare = dir.join("origin.git");
            sh(&dir, &["init", "-q", "--bare", s(&bare)]);
            sh(&root, &["remote", "add", "origin", s(&bare)]);
            sh(&root, &["push", "-q", "origin", "main", "cook"]);
        } else {
            sh(&root, &["merge", "-q", "--ff-only", "cook"]);
        }
        write(&wt.join("target/debug/acme"), &"x".repeat(64 * 1024));
        write(&wt.join("web/node_modules/left-pad/index.js"), "x\n");
        write(&wt.join(".kr-report.md"), "Outcome: done\n");
        let home = Home::new(dir.join("home"));
        let cook = TaskMeta {
            id: task_id("r-c1"),
            role: Role::Cook,
            repo: "acme/app".into(),
            root: root.clone(),
            worktree: Some(wt.clone()),
            agent: kitchn_core::Agent::Claude,
            window: None,
            block: Some(BlockId::new("block:1").unwrap_or_else(|e| unreachable!("{e}"))),
            issue: None,
            pr: None,
            branch: Some("cook".into()),
            subject: None,
            created_at: None,
            released_at: None,
            done: None,
            extra: BTreeMap::new(),
        };
        home.save(&cook).unwrap_or_else(|e| unreachable!("{e}"));
        let log = dir.join("cargo.log");
        let cargo = fake_cargo(
            &dir,
            "cargo",
            &log,
            "printf '{\"target_directory\":\"%s/target\"}' \"$PWD\"",
            "rm -rf \"$3\"",
        );
        Self {
            _tmp: tmp,
            dir,
            home,
            root,
            wt,
            cargo,
        }
    }

    /// Moves the cook's worktree to the trash with `kitchn dishwash
    /// --confirm`: its entry's name and folder.
    fn trashed(&self) -> (String, PathBuf) {
        let rex = rex(&self.dir);
        let washed = super::super::run_in(&self.home, &rex, true, &["r-c1".into()], false, &|_| {
            crate::code_host::CodeHost::Local { name: "app".into() }
        })
        .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(
            matches!(washed.as_slice(), [super::super::Washed::Released { .. }]),
            "{washed:?}"
        );
        let path = PathBuf::from(
            self.load("r-c1")
                .extra_str("trash_path")
                .unwrap_or_default(),
        );
        let name = path
            .file_name()
            .map_or_default(|n| n.to_string_lossy().into_owned());
        (name, path)
    }

    fn load(&self, id: &str) -> TaskMeta {
        self.home
            .load(&task_id(id))
            .unwrap_or_else(|e| unreachable!("{e}"))
    }

    fn save(&self, m: &TaskMeta) {
        self.home.save(m).unwrap_or_else(|e| unreachable!("{e}"));
    }

    fn entry(&self, name: &str) -> TrashEntry {
        let text = fs::read_to_string(manifest_path(&self.home, name)).unwrap_or_default();
        serde_json::from_str(&text).unwrap_or_else(|e| unreachable!("{e}"))
    }

    /// An `--empty` preview: one ledger line per entry, and its token.
    fn preview_with_token(&self) -> (String, String) {
        let (rows, token) = empty_in(&self.home, None, &[]).unwrap_or_else(|e| unreachable!("{e}"));
        (ledger(&rows), token)
    }

    fn preview(&self) -> String {
        self.preview_with_token().0
    }

    /// A preview, then a confirmation with its token.
    fn confirm(&self) -> String {
        let (_, token) = self.preview_with_token();
        let (rows, _) =
            empty_in(&self.home, Some(&token), &[]).unwrap_or_else(|e| unreachable!("{e}"));
        ledger(&rows)
    }

    fn trim_preview(&self) -> (String, String) {
        let (rows, token) =
            trim_in(&self.home, &self.cargo, None, &[]).unwrap_or_else(|e| unreachable!("{e}"));
        (ledger(&rows), token)
    }

    fn trim_confirm_with(&self, cargo: &Path) -> String {
        let (rows, token) =
            trim_in(&self.home, cargo, None, &[]).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(!rows.is_empty());
        let (rows, _) =
            trim_in(&self.home, cargo, Some(&token), &[]).unwrap_or_else(|e| unreachable!("{e}"));
        ledger(&rows)
    }

    fn cargo_log(&self) -> String {
        fs::read_to_string(self.dir.join("cargo.log")).unwrap_or_default()
    }

    /// Releases the cook without moving its worktree, recording the
    /// checkout it left, as dishwash does for a worktree another task keeps.
    fn released_in_place(&self) {
        let mut m = self.load("r-c1");
        m.released_at = Some("2026-12-21T10:00:00Z".into());
        let left = checkout_of(&self.wt).unwrap_or_else(|e| unreachable!("{e}"));
        m.extra.insert(
            super::super::CHECKOUT.into(),
            serde_json::to_value(left).unwrap_or_default(),
        );
        self.save(&m);
    }
}

fn ledger(rows: &[Row]) -> String {
    rows.iter().map(|r| r.ledger() + "\n").collect()
}

/// A `rex` under which the cook is idle and its pane closes.
fn rex(dir: &Path) -> RexCli {
    crate::test_rex::script(
        dir,
        "  'session list') exit 0 ;;\n  *program_status*) printf '{\"records\":[{\"state\":\"idle\"}]}'; exit 0 ;;\n  'block close'*) exit 0 ;;",
    )
}

/// A program `name` in `dir` that runs `body`.
fn fake(dir: &Path, name: &str, body: &str) -> PathBuf {
    let bin = dir.join(name);
    crate::test_exe::write(&bin, &format!("#!/bin/sh\n{body}\n"));
    bin
}

/// A `cargo` that answers `metadata` with `metadata` (shell), and for
/// `clean --target-dir <dir>` logs where it ran to `log` and runs `clean`.
fn fake_cargo(dir: &Path, name: &str, log: &Path, metadata: &str, clean: &str) -> PathBuf {
    fake(
        dir,
        name,
        &format!(
            "case \"$1\" in\nmetadata) {metadata} ;;\nclean) echo \"$PWD $*\" >> '{}'; {clean} ;;\nesac",
            log.display()
        ),
    )
}

/// The one line a run gives, kept: its reason.
#[track_caller]
fn kept_for(out: &str, name: &str) -> String {
    let prefix = format!("keep {name}: ");
    out.strip_prefix(&prefix).map_or_else(
        || unreachable!("not kept: {out}"),
        |r| r.trim_end().to_owned(),
    )
}

/// Every file under `dir` but the status figures, with its bytes.
fn snapshot(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn walk(dir: &Path, all: &mut BTreeMap<PathBuf, Vec<u8>>) {
        for item in fs::read_dir(dir).into_iter().flatten().flatten() {
            let p = item.path();
            if p.is_dir() && !p.is_symlink() {
                walk(&p, all);
            } else if p.file_name() != Some(std::ffi::OsStr::new("dishwash-preview.json")) {
                all.insert(p.clone(), fs::read(&p).unwrap_or_default());
            }
        }
    }
    let mut all = BTreeMap::new();
    walk(dir, &mut all);
    all
}

fn rev(dir: &Path, what: &str) -> String {
    sh(dir, &["rev-parse", what]).trim().to_owned()
}

#[test]
fn the_preview_proves_measures_and_deletes_nothing() {
    let h = House::new(false);
    let (name, _) = h.trashed();
    let before = snapshot(&h.dir);
    let (rows, token) = empty_in(&h.home, None, &[]).unwrap_or_else(|e| unreachable!("{e}"));
    let [row] = rows.as_slice() else {
        unreachable!("{rows:?}")
    };
    assert_eq!(row.ledger(), format!("would empty {name}"));
    assert_eq!(row.assessed.evidence, Some(Evidence::Merged));
    let (total, rebuildable) = (
        row.assessed.size.unwrap_or(0),
        row.assessed.rebuildable.unwrap_or(0),
    );
    assert!(rebuildable >= 64 * 1024 && total > rebuildable, "{row:?}");
    assert_eq!(token.len(), 12);
    assert_eq!(h.preview_with_token().1, token, "same state, same token");
    assert_eq!(snapshot(&h.dir), before);
}

#[test]
fn git_removes_a_clean_entry_and_its_pin_and_branch_stay() {
    let h = House::new(false);
    let (name, path) = h.trashed();
    let head = h.entry(&name).checkout.head;
    assert_eq!(h.confirm(), format!("done empty {name}\n"));
    assert!(!path.exists());
    assert!(!sh(&h.root, &["worktree", "list"]).contains(&name));
    assert_eq!(rev(&h.root, &format!("refs/kitchn/kept/{name}")), head);
    assert_eq!(rev(&h.root, "refs/heads/cook"), head);
    assert!(h.load("r-c1").extra_str("trash_emptied_at").is_some());
    assert!(!manifest_path(&h.home, &name).exists());
    assert!(emptied_dir(&h.home).join(format!("{name}.json")).is_file());
    assert_eq!(h.preview(), "");
}

#[test]
fn git_refuses_a_dirty_or_locked_entry_and_its_words_keep_it() {
    let h = House::new(false);
    let (name, path) = h.trashed();
    write(&path.join("notes.txt"), "mine\n");
    assert_eq!(h.preview(), format!("would empty {name}\n"));
    let why = kept_for(&h.confirm(), &name);
    assert!(
        why.contains("contains modified or untracked files"),
        "{why}"
    );
    assert_eq!(
        fs::read_to_string(path.join("notes.txt")).unwrap_or_default(),
        "mine\n"
    );
    fs::remove_file(path.join("notes.txt")).unwrap_or_else(|e| unreachable!("{e}"));
    write(&path.join("a.txt"), "edited\n");
    let why = kept_for(&h.confirm(), &name);
    assert!(
        why.contains("contains modified or untracked files"),
        "{why}"
    );
    sh(&path, &["checkout", "--", "a.txt"]);
    sh(&h.root, &["worktree", "lock", s(&path)]);
    let why = kept_for(&h.confirm(), &name);
    assert!(why.contains("locked"), "{why}");
    assert!(path.join("target/debug/acme").is_file());
    assert!(manifest_path(&h.home, &name).is_file());
    assert!(h.load("r-c1").extra_str("trash_emptied_at").is_none());
}

#[test]
fn ignored_files_outside_build_output_keep_the_entry() {
    let h = House::new(false);
    let (name, path) = h.trashed();
    write(&path.join(".env"), "TOKEN=1\n");
    write(&path.join("data/local.sqlite"), "rows\n");
    write(&path.join("node_modules/stray/index.js"), "x\n");
    let mut exclude = fs::read_to_string(h.root.join(".git/info/exclude")).unwrap_or_default();
    exclude.push_str(".env\ndata/\n");
    fs::write(h.root.join(".git/info/exclude"), exclude).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(
        kept_for(&h.confirm(), &name),
        "ignored files outside build output: .env, data, node_modules"
    );
    assert_eq!(
        fs::read_to_string(path.join(".env")).unwrap_or_default(),
        "TOKEN=1\n"
    );
    assert!(path.join("data/local.sqlite").is_file());
    // The cook's report counts only while it matches its archived copy.
    fs::remove_file(path.join(".env")).unwrap_or_else(|e| unreachable!("{e}"));
    fs::remove_dir_all(path.join("data")).unwrap_or_else(|e| unreachable!("{e}"));
    fs::remove_dir_all(path.join("node_modules")).unwrap_or_else(|e| unreachable!("{e}"));
    write(&path.join(".kr-report.md"), "Outcome: changed later\n");
    assert_eq!(
        kept_for(&h.confirm(), &name),
        "ignored files outside build output: .kr-report.md"
    );
    fs::copy(
        h.home.task_dir(&task_id("r-c1")).join("report.md"),
        path.join(".kr-report.md"),
    )
    .unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(h.confirm(), format!("done empty {name}\n"));
}

#[test]
fn a_confirmation_acts_only_on_its_preview_s_token() {
    let h = House::new(false);
    let (name, path) = h.trashed();
    let (_, token) = h.preview_with_token();
    assert!(empty_in(&h.home, Some("0123456789ab"), &[]).is_err());
    assert!(path.is_dir());
    // Changed since the preview: an untracked file.
    write(&path.join("late.txt"), "x\n");
    let refused = empty_in(&h.home, Some(&token), &[]);
    assert!(
        refused.as_ref().is_err_and(|e| {
            let e = e.to_string();
            e.contains("nothing was deleted")
                && e.contains("kitchn dishwash --empty")
                && !e.contains("--confirm")
        }),
        "{refused:?}"
    );
    assert!(path.join("late.txt").is_file());
    fs::remove_file(path.join("late.txt")).unwrap_or_else(|e| unreachable!("{e}"));
    // A scoped preview binds a scoped confirmation.
    let only = std::slice::from_ref(&name);
    let (rows, scoped) = empty_in(&h.home, None, only).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(ledger(&rows), format!("would empty {name}\n"));
    let (done, _) = empty_in(&h.home, Some(&scoped), only).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(ledger(&done), format!("done empty {name}\n"));
}

#[test]
fn the_preview_names_the_confirmation_it_binds_and_errors_never_do() {
    let h = House::new(false);
    let (name, _) = h.trashed();
    let (rows, token) = empty_in(&h.home, None, &[]).unwrap_or_else(|e| unreachable!("{e}"));
    let look = Look::plain("2026-12-31T10:00:00Z", "/nowhere");
    let text = show::render(&look, show::Kind::Empty, &rows, false, &token);
    assert!(text.starts_with("1 can be emptied ("), "{text}");
    assert!(text.contains("(preview: nothing was deleted)"), "{text}");
    assert!(
        text.contains("merged") && text.contains("git worktree remove"),
        "{text}"
    );
    assert!(
        text.contains(&format!(
            "next: kitchn dishwash --empty --confirm={token} {name}, once the owner approves"
        )),
        "{text}"
    );
    assert_eq!(
        show::render(&look, show::Kind::Empty, &[], false, &token),
        "The trash is empty.\n"
    );
    assert_eq!(
        show::render(&look, show::Kind::Trim, &[], true, &token),
        "No build output to trim.\n"
    );
    let mut failed = rows.clone();
    if let Some(r) = failed.first_mut() {
        r.outcome = Outcome::Failed("disk full".into());
    }
    let text = show::render(&look, show::Kind::Trim, &failed, true, &token);
    assert!(
        text.contains(&format!(
            "disk full; preview it again: kitchn dishwash --trim {name}"
        )),
        "{text}"
    );
    assert!(!text.contains("--confirm"), "{text}");
    assert!(show::failed(&failed).is_err());
}

#[test]
fn pushed_merged_or_pinned_work_may_go_and_the_preview_says_which() {
    let h = House::new(true);
    let (name, _) = h.trashed();
    let (rows, _) = empty_in(&h.home, None, &[]).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(
        rows.first().and_then(|r| r.assessed.evidence),
        Some(Evidence::Pushed)
    );
    // Gone from origin: the pin still holds it.
    sh(&h.dir.join("origin.git"), &["branch", "-D", "cook"]);
    sh(&h.root, &["fetch", "-q", "--prune", "origin"]);
    let (rows, _) = empty_in(&h.home, None, &[]).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(
        rows.first().and_then(|r| r.assessed.evidence),
        Some(Evidence::PinOnly)
    );
    assert_eq!(h.confirm(), format!("done empty {name}\n"));
}

#[test]
fn a_missing_or_moved_pin_keeps_the_entry() {
    let h = House::new(false);
    let (name, path) = h.trashed();
    let pin = format!("refs/kitchn/kept/{name}");
    sh(&h.root, &["update-ref", &pin, "main~1"]);
    assert_eq!(
        kept_for(&h.preview(), &name),
        "its pin is gone or no longer names its HEAD"
    );
    sh(&h.root, &["update-ref", "-d", &pin]);
    assert_eq!(
        kept_for(&h.preview(), &name),
        "its pin is gone or no longer names its HEAD"
    );
    assert!(path.is_dir());
}

#[test]
fn a_protected_used_unreleased_or_reused_task_keeps_the_entry() {
    let h = House::new(false);
    let (name, path) = h.trashed();
    let mut m = h.load("r-c1");
    m.extra
        .insert("protected_at".into(), "2026-12-21T10:00:00Z".into());
    h.save(&m);
    assert_eq!(
        kept_for(&h.preview(), &name),
        "protected until you decide on it"
    );
    m.extra.remove("protected_at");
    let released = m.released_at.take();
    h.save(&m);
    assert_eq!(
        kept_for(&h.preview(), &name),
        "its task is not released (kitchn dishwash finishes a release)"
    );
    m.released_at = released;
    h.save(&m);
    let mut user = m.clone();
    user.id = task_id("r-c2");
    user.worktree = Some(path.clone());
    user.released_at = None;
    user.extra.clear();
    h.save(&user);
    assert_eq!(kept_for(&h.preview(), &name), "r-c2 uses the worktree");
    fs::remove_dir_all(h.home.task_dir(&task_id("r-c2"))).unwrap_or_else(|e| unreachable!("{e}"));
    m.extra.remove("trash_path");
    h.save(&m);
    assert_eq!(
        kept_for(&h.preview(), &name),
        "its task record no longer names it"
    );
    assert!(path.is_dir());
}

#[test]
fn a_forged_restoring_changed_unlisted_or_symlinked_entry_is_kept() {
    let h = House::new(false);
    let (name, path) = h.trashed();
    let good = h.entry(&name);
    let mut restoring = good.clone();
    restoring.restoring_at = Some("2026-12-21T10:00:00Z".into());
    super::super::write_entry(&h.home, &name, &restoring).unwrap_or_else(|e| unreachable!("{e}"));
    assert!(kept_for(&h.preview(), &name).starts_with("a restore was cut short"));
    let mut forged = good.clone();
    forged.path = h.wt.clone();
    super::super::write_entry(&h.home, &name, &forged).unwrap_or_else(|e| unreachable!("{e}"));
    assert!(kept_for(&h.preview(), &name).starts_with("its manifest cannot be trusted"));
    super::super::write_entry(&h.home, &name, &good).unwrap_or_else(|e| unreachable!("{e}"));
    sh(&path, &["checkout", "-q", "--detach", "main~1"]);
    assert_eq!(
        kept_for(&h.preview(), &name),
        "the checkout in the trash changed since it was judged"
    );
    sh(&path, &["checkout", "-q", "cook"]);
    let hidden = h.dir.join("hidden");
    fs::rename(&path, &hidden).unwrap_or_else(|e| unreachable!("{e}"));
    std::os::unix::fs::symlink(&hidden, &path).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(
        kept_for(&h.preview(), &name),
        format!("{} is a symlink", path.display())
    );
    fs::remove_file(&path).unwrap_or_else(|e| unreachable!("{e}"));
    // Gone, but still listed: not removed by kitchn.
    assert!(kept_for(&h.preview(), &name).contains("git still lists it"));
    sh(&h.root, &["worktree", "repair", s(&hidden)]);
    fs::create_dir(&path).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(
        kept_for(&h.preview(), &name),
        "git does not list it as a worktree of its repository"
    );
    assert!(hidden.join("a.txt").is_file());
}

#[test]
fn a_run_cut_short_after_git_removed_the_checkout_is_finished() {
    let h = House::new(false);
    let (name, path) = h.trashed();
    sh(&h.root, &["worktree", "remove", s(&path)]);
    assert_eq!(h.preview(), format!("would finish {name}\n"));
    // The task id was used again meanwhile: its record stays as it is.
    let mut fresh = h.load("r-c1");
    fresh.extra.remove("trash_path");
    h.save(&fresh);
    assert_eq!(
        kept_for(&h.preview(), &name),
        "its task record no longer names it"
    );
    let mut back = h.load("r-c1");
    back.extra
        .insert("trash_path".into(), s(&path).to_owned().into());
    h.save(&back);
    assert_eq!(h.confirm(), format!("done finish {name}\n"));
    assert!(emptied_dir(&h.home).join(format!("{name}.json")).is_file());
    assert!(h.load("r-c1").extra_str("trash_emptied_at").is_some());
}

#[test]
fn restore_after_empty_checks_the_branch_out_again() {
    let h = House::new(false);
    let (name, _) = h.trashed();
    let head = h.entry(&name).checkout.head;
    h.confirm();
    // The branch moved on after the entry was emptied.
    let side = h.dir.join("side");
    sh(&h.root, &["worktree", "add", "-q", s(&side), "cook"]);
    sh(&side, &["commit", "-q", "--allow-empty", "-m", "later"]);
    let later = rev(&side, "HEAD");
    sh(&h.root, &["worktree", "remove", s(&side)]);
    let (to, opened) =
        super::super::restore_in(&h.home, &task_id("r-c1")).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(to, h.wt);
    assert_eq!(opened, vec![task_id("r-c1")]);
    assert_eq!(rev(&h.wt, "HEAD"), later);
    assert_eq!(sh(&h.wt, &["branch", "--show-current"]).trim(), "cook");
    assert_eq!(rev(&h.root, &format!("refs/kitchn/kept/{name}")), head);
    let m = h.load("r-c1");
    assert!(m.released_at.is_none() && m.extra_str("protected_at").is_some());
    assert!(m.extra_str("trash_emptied_at").is_none());
    assert!(!emptied_dir(&h.home).join(format!("{name}.json")).exists());
    assert!(super::super::restore_in(&h.home, &task_id("r-c1")).is_err());
}

#[test]
fn restore_after_empty_without_its_branch_detaches_at_the_pin() {
    let h = House::new(false);
    let (name, _) = h.trashed();
    let head = h.entry(&name).checkout.head;
    h.confirm();
    sh(&h.root, &["branch", "-D", "cook"]);
    // The pin moved after: the recorded commit is what comes back.
    sh(
        &h.root,
        &["update-ref", &format!("refs/kitchn/kept/{name}"), "main~1"],
    );
    let (to, _) =
        super::super::restore_in(&h.home, &task_id("r-c1")).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(to, h.wt);
    assert_eq!(rev(&h.wt, "HEAD"), head);
    assert_eq!(sh(&h.wt, &["branch", "--show-current"]).trim(), "");
}

#[test]
fn restore_after_empty_reaches_a_peer_and_refuses_a_taken_path() {
    let h = House::new(false);
    let (name, _) = h.trashed();
    let mut peer = h.load("r-c1");
    peer.id = task_id("r-c1-inspect-1");
    peer.role = Role::Inspector;
    peer.extra.clear();
    h.save(&peer);
    let mut with_peer = h.entry(&name);
    with_peer.with.push(super::super::Peer {
        task: "r-c1-inspect-1".into(),
        worktree: h.wt.clone(),
        released_at: peer.released_at.clone().unwrap_or_default(),
    });
    super::super::write_entry(&h.home, &name, &with_peer).unwrap_or_else(|e| unreachable!("{e}"));
    h.confirm();
    fs::create_dir_all(&h.wt).unwrap_or_else(|e| unreachable!("{e}"));
    write(&h.wt.join("other.txt"), "someone else's\n");
    let refused = super::super::restore_in(&h.home, &task_id("r-c1-inspect-1"));
    assert!(
        refused
            .as_ref()
            .is_err_and(|e| e.to_string().contains("is taken")),
        "{refused:?}"
    );
    fs::remove_dir_all(&h.wt).unwrap_or_else(|e| unreachable!("{e}"));
    // Someone's own checkout of the same branch there: never adopted.
    sh(&h.root, &["worktree", "add", "-q", s(&h.wt), "cook"]);
    let refused = super::super::restore_in(&h.home, &task_id("r-c1"));
    assert!(
        refused
            .as_ref()
            .is_err_and(|e| e.to_string().contains("is taken")),
        "{refused:?}"
    );
    assert!(emptied_dir(&h.home).join(format!("{name}.json")).is_file());
    assert!(h.load("r-c1").released_at.is_some());
    sh(&h.root, &["worktree", "remove", s(&h.wt)]);
    let (_, opened) = super::super::restore_in(&h.home, &task_id("r-c1-inspect-1"))
        .unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(opened, vec![task_id("r-c1-inspect-1"), task_id("r-c1")]);
}

#[test]
fn trim_runs_cargo_clean_and_removes_node_modules_only() {
    let h = House::new(false);
    let (name, path) = h.trashed();
    // Ignored, but next to no lockfile: not trim's.
    write(&path.join("node_modules/stray/index.js"), "x\n");
    let (rows, token) =
        trim_in(&h.home, &h.cargo, None, &[]).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(ledger(&rows), format!("would trim {name}\n"));
    let a = rows.first().map_or_default(|r| r.assessed.clone());
    assert_eq!(a.cargo, vec![".".to_owned()]);
    assert_eq!(a.node, vec!["web/node_modules".to_owned()]);
    assert!(a.rebuildable.unwrap_or(0) >= 64 * 1024);
    assert_eq!(h.cargo_log(), "", "a preview runs nothing");
    assert!(trim_in(&h.home, &h.cargo, Some("0123456789ab"), &[]).is_err());
    assert!(path.join("target").is_dir() && path.join("web/node_modules").is_dir());
    let (done, _) =
        trim_in(&h.home, &h.cargo, Some(&token), &[]).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(ledger(&done), format!("done trim {name}\n"));
    assert_eq!(
        h.cargo_log(),
        format!("{p} clean --target-dir {p}/target\n", p = path.display())
    );
    assert!(!path.join("target").exists() && !path.join("web/node_modules").exists());
    assert!(
        path.join("node_modules/stray/index.js").is_file(),
        "no lockfile next to it"
    );
    assert!(path.join("web/package-lock.json").is_file() && path.join("a.txt").is_file());
    assert_eq!(h.trim_preview().0, "");
}

#[test]
fn trim_leaves_node_modules_with_tracked_files_alone() {
    let h = House::new(false);
    let (name, path) = h.trashed();
    write(&path.join("web/node_modules/vendored.js"), "x\n");
    sh(&path, &["add", "-f", "web/node_modules/vendored.js"]);
    sh(&path, &["commit", "-qm", "vendored"]);
    let mut entry = h.entry(&name);
    entry.checkout = checkout_of(&path).unwrap_or_else(|e| unreachable!("{e}"));
    super::super::write_entry(&h.home, &name, &entry).unwrap_or_else(|e| unreachable!("{e}"));
    let (rows, _) = trim_in(&h.home, &h.cargo, None, &[]).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(
        rows.first().map(|r| r.assessed.node.clone()),
        Some(Vec::new())
    );
    assert_eq!(h.trim_confirm_with(&h.cargo), format!("done trim {name}\n"));
    assert!(!path.join("target").exists());
    assert!(path.join("web/node_modules/vendored.js").is_file());
    assert!(path.join("web/node_modules/left-pad/index.js").is_file());
}

#[test]
fn cargo_s_refusal_keeps_the_worktree_in_its_own_words() {
    let h = House::new(false);
    let (name, path) = h.trashed();
    let refusing = fake(
        &h.dir,
        "cargo-refusing",
        "echo 'error: no targets specified in the manifest' >&2; exit 101",
    );
    let (rows, _) = trim_in(&h.home, &refusing, None, &[]).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(
        kept_for(&ledger(&rows), &name),
        "cargo metadata in .: error: no targets specified in the manifest"
    );
    assert!(path.join("target/debug/acme").is_file());
    assert!(path.join("web/node_modules/left-pad/index.js").is_file());
}

#[test]
fn a_trim_cut_short_by_cargo_is_partial_and_fails_the_command() {
    let h = House::new(false);
    let (name, path) = h.trashed();
    // A second crate, which cargo refuses to clean.
    write(
        &path.join("tools/Cargo.toml"),
        "[package]\nname = \"tools\"\n",
    );
    sh(&path, &["add", "tools/Cargo.toml"]);
    sh(&path, &["commit", "-qm", "tools"]);
    write(&path.join("tools/target/debug/t"), "x\n");
    let mut entry = h.entry(&name);
    entry.checkout = checkout_of(&path).unwrap_or_else(|e| unreachable!("{e}"));
    super::super::write_entry(&h.home, &name, &entry).unwrap_or_else(|e| unreachable!("{e}"));
    let fussy = fake_cargo(
        &h.dir,
        "cargo-fussy",
        &h.dir.join("cargo.log"),
        "printf '{\"target_directory\":\"%s/target\"}' \"$PWD\"",
        "case \"$PWD\" in */tools) echo 'error: busy' >&2; exit 101 ;; esac; rm -rf \"$3\"",
    );
    let (rows, token) = trim_in(&h.home, &fussy, None, &[]).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(
        rows.first().map(|r| r.assessed.cargo.clone()),
        Some(vec![".".to_owned(), "tools".to_owned()])
    );
    let (done, _) =
        trim_in(&h.home, &fussy, Some(&token), &[]).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(
        ledger(&done),
        format!("partial {name}: cargo clean in . done, then cargo clean in tools: error: busy\n")
    );
    assert!(
        show::failed(&done).is_err(),
        "a partial trim fails the command"
    );
    assert!(!path.join("target").exists());
    assert!(path.join("tools/target/debug/t").is_file());
    assert!(path.join("web/node_modules/left-pad/index.js").is_file());
}

#[test]
fn trim_refuses_paths_that_lead_outside_the_checkout() {
    let h = House::new(false);
    let (name, path) = h.trashed();
    let outside = h.dir.join("outside");
    write(&outside.join("node_modules/keep.js"), "precious\n");
    write(&outside.join("package-lock.json"), "{}\n");
    // The package folder replaced by a link to another tree.
    fs::rename(path.join("web"), h.dir.join("web-moved")).unwrap_or_else(|e| unreachable!("{e}"));
    std::os::unix::fs::symlink(&outside, path.join("web")).unwrap_or_else(|e| unreachable!("{e}"));
    let (rows, _) = trim_in(&h.home, &h.cargo, None, &[]).unwrap_or_else(|e| unreachable!("{e}"));
    assert!(
        kept_for(&ledger(&rows), &name).ends_with("web is a symlink"),
        "{}",
        ledger(&rows)
    );
    fs::remove_file(path.join("web")).unwrap_or_else(|e| unreachable!("{e}"));
    fs::rename(h.dir.join("web-moved"), path.join("web")).unwrap_or_else(|e| unreachable!("{e}"));
    // target/ itself a link.
    fs::rename(path.join("target"), h.dir.join("target-moved"))
        .unwrap_or_else(|e| unreachable!("{e}"));
    std::os::unix::fs::symlink(h.dir.join("target-moved"), path.join("target"))
        .unwrap_or_else(|e| unreachable!("{e}"));
    let (rows, _) = trim_in(&h.home, &h.cargo, None, &[]).unwrap_or_else(|e| unreachable!("{e}"));
    assert!(kept_for(&ledger(&rows), &name).ends_with("target is a symlink"));
    fs::remove_file(path.join("target")).unwrap_or_else(|e| unreachable!("{e}"));
    fs::rename(h.dir.join("target-moved"), path.join("target"))
        .unwrap_or_else(|e| unreachable!("{e}"));
    // Cargo's own target folder elsewhere (CARGO_TARGET_DIR, a config).
    let shared = h.dir.join("shared-target");
    write(&shared.join("debug/other"), "someone else's build\n");
    let elsewhere = fake_cargo(
        &h.dir,
        "cargo-shared",
        &h.dir.join("cargo.log"),
        &format!(
            "printf '{{\"target_directory\":\"%s\"}}' '{}'",
            shared.display()
        ),
        "rm -rf \"$3\"",
    );
    let (rows, _) = trim_in(&h.home, &elsewhere, None, &[]).unwrap_or_else(|e| unreachable!("{e}"));
    assert!(
        kept_for(&ledger(&rows), &name).contains("outside the checkout"),
        "{}",
        ledger(&rows)
    );
    assert!(outside.join("node_modules/keep.js").is_file());
    assert!(shared.join("debug/other").is_file());
    assert_eq!(h.cargo_log(), "");
}

#[test]
fn the_trim_token_binds_cargo_s_target_folder() {
    let h = House::new(false);
    let (name, path) = h.trashed();
    let pick = h.dir.join("pick");
    fs::write(&pick, format!("{}/target", path.display())).unwrap_or_else(|e| unreachable!("{e}"));
    let moving = fake_cargo(
        &h.dir,
        "cargo-moving",
        &h.dir.join("cargo.log"),
        &format!(
            "printf '{{\"target_directory\":\"%s\"}}' \"$(cat '{}')\"",
            pick.display()
        ),
        "rm -rf \"$3\"",
    );
    let (rows, token) =
        trim_in(&h.home, &moving, None, &[]).unwrap_or_else(|e| unreachable!("{e}"));
    assert!(
        rows.first()
            .is_some_and(|r| r.assessed.paths.iter().any(|p| p.starts_with("env CARGO"))),
        "{rows:?}"
    );
    // Cargo now names another folder (still inside): the token is stale.
    write(&path.join("web/target/x"), "x\n");
    fs::write(&pick, format!("{}/web/target", path.display()))
        .unwrap_or_else(|e| unreachable!("{e}"));
    assert!(trim_in(&h.home, &moving, Some(&token), &[]).is_err());
    assert!(path.join("target/debug/acme").is_file() && path.join("web/target/x").is_file());
    assert_eq!(h.cargo_log(), "");
    let _ = name;
}

#[test]
fn each_entry_is_judged_again_right_before_its_effect() {
    let h = House::new(false);
    let (name, path) = h.trashed();
    let (rows, _) = empty_in(&h.home, None, &[]).unwrap_or_else(|e| unreachable!("{e}"));
    let (trims, _) = trim_in(&h.home, &h.cargo, None, &[]).unwrap_or_else(|e| unreachable!("{e}"));
    // Its checkout moves after the batch was judged, as another entry is
    // being emptied.
    sh(&path, &["checkout", "-q", "--detach", "main~1"]);
    let row = rows.first().cloned().unwrap_or_else(|| unreachable!());
    assert_eq!(
        run_entry(&h.home, &row),
        Outcome::Kept(Stay::Check(Keep::Changed("the entry")))
    );
    let trim = trims.first().cloned().unwrap_or_else(|| unreachable!());
    assert_eq!(
        super::trim::run_target_for_test(&h.home, &h.cargo, &trim),
        Outcome::Kept(Stay::Check(Keep::Changed("the worktree")))
    );
    assert!(path.join("target/debug/acme").is_file());
    assert!(manifest_path(&h.home, &name).is_file());
    assert_eq!(h.cargo_log(), "");
}

#[test]
fn an_unreadable_task_record_keeps_every_worktree() {
    let h = House::new(false);
    h.released_in_place();
    let bad = h.home.task_dir(&task_id("r-x9"));
    fs::create_dir_all(&bad).unwrap_or_else(|e| unreachable!("{e}"));
    fs::write(bad.join("meta.json"), "{ not json").unwrap_or_else(|e| unreachable!("{e}"));
    let out = h.trim_preview().0;
    assert!(
        kept_for(&out, "r-c1").starts_with("a task record is unreadable"),
        "{out}"
    );
    assert!(h.wt.join("target/debug/acme").is_file());
}

#[test]
fn protect_reaches_a_trashed_entry_and_keeps_it() {
    let h = House::new(false);
    let (name, path) = h.trashed();
    crate::ops::protect_in(&h.home, false, &["r-c1".into()])
        .unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(
        kept_for(&h.preview(), &name),
        "protected until you decide on it"
    );
    assert_eq!(
        kept_for(&h.trim_preview().0, &name),
        "protected until you decide on it"
    );
    assert!(path.join("target").is_dir());
}

#[test]
fn only_branches_and_remote_branches_count_as_evidence() {
    let h = House::new(false);
    let (name, _) = h.trashed();
    let head = h.entry(&name).checkout.head;
    let evidence = || {
        empty_in(&h.home, None, &[])
            .unwrap_or_else(|e| unreachable!("{e}"))
            .0
            .first()
            .and_then(|r| r.assessed.evidence)
    };
    assert_eq!(evidence(), Some(Evidence::Merged), "main has it");
    sh(&h.root, &["update-ref", "refs/heads/main", "main~1"]);
    assert_eq!(evidence(), Some(Evidence::PinOnly));
    sh(&h.root, &["tag", "v1", &head]);
    sh(&h.root, &["update-ref", "refs/stash", &head]);
    assert_eq!(
        evidence(),
        Some(Evidence::PinOnly),
        "tags and stashes do not count"
    );
    sh(&h.root, &["update-ref", "refs/remotes/upstream/x", &head]);
    assert_eq!(evidence(), Some(Evidence::Merged));
}

#[test]
fn restore_after_trim_brings_the_checkout_back() {
    let h = House::new(false);
    let (name, _) = h.trashed();
    let head = h.entry(&name).checkout.head;
    assert_eq!(h.trim_confirm_with(&h.cargo), format!("done trim {name}\n"));
    let (back, _) =
        super::super::restore_in(&h.home, &task_id("r-c1")).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(back, h.wt);
    assert_eq!(rev(&h.wt, "HEAD"), head);
    assert_eq!(sh(&h.wt, &["status", "--porcelain"]), "");
    assert!(!h.wt.join("target").exists());
}

#[test]
fn trim_reaches_released_leftovers_with_records_but_never_open_or_protected_tasks() {
    let h = House::new(false);
    assert_eq!(h.trim_preview().0, "", "open: never listed");
    h.released_in_place();
    let mut m = h.load("r-c1");
    m.extra
        .insert("protected_at".into(), "2026-12-21T10:00:00Z".into());
    h.save(&m);
    assert_eq!(h.trim_preview().0, "", "protected: never listed");
    m.extra.remove("protected_at");
    let left = m.extra.remove(super::super::CHECKOUT);
    h.save(&m);
    assert!(
        kept_for(&h.trim_preview().0, "r-c1").contains("does not say which checkout it left"),
        "{}",
        h.trim_preview().0
    );
    m.extra
        .insert(super::super::CHECKOUT.into(), left.unwrap_or_default());
    h.save(&m);
    sh(&h.wt, &["checkout", "-q", "--detach", "main~1"]);
    assert_eq!(
        kept_for(&h.trim_preview().0, "r-c1"),
        "the checkout at its worktree path changed since it was judged"
    );
    sh(&h.wt, &["checkout", "-q", "cook"]);
    assert_eq!(h.trim_confirm_with(&h.cargo), "done trim r-c1\n");
    assert!(!h.wt.join("target").exists() && h.wt.join("b.txt").is_file());
}

#[test]
fn status_counts_only_what_a_preview_found_it_can_free() {
    let h = House::new(false);
    assert_eq!(trash_line(&h.home), None);
    let (name, _) = h.trashed();
    let line = trash_line(&h.home).unwrap_or_default();
    assert!(line.starts_with("trash: 1 entry, "), "{line}");
    assert!(line.contains("preview what they can free"), "{line}");
    let mut m = h.load("r-c1");
    m.extra
        .insert("protected_at".into(), "2026-12-21T10:00:00Z".into());
    h.save(&m);
    assert!(kept_for(&h.preview(), &name).starts_with("protected"));
    let line = trash_line(&h.home).unwrap_or_default();
    assert!(line.contains("--empty frees 0M"), "{line}");
    m.extra.remove("protected_at");
    h.save(&m);
    let (rows, _) = empty_in(&h.home, None, &[]).unwrap_or_else(|e| unreachable!("{e}"));
    let size = rows.first().and_then(|r| r.assessed.size).unwrap_or(0);
    let line = trash_line(&h.home).unwrap_or_default();
    assert!(
        line.contains(&format!(
            "--empty frees {}",
            crate::util::human_kb(size / 1024)
        )),
        "{line}"
    );
}

#[test]
fn naming_an_unknown_entry_is_refused() {
    let h = House::new(false);
    h.trashed();
    assert!(empty_in(&h.home, None, &["nope".into()]).is_err());
    assert!(trim_in(&h.home, &h.cargo, None, &["nope".into()]).is_err());
}

/// A program that notes in `log` whether another process holds the house
/// lock as it runs, then runs `then`.
fn lock_probe(h: &House, name: &str, log: &Path, then: &str) -> PathBuf {
    fake(
        &h.dir,
        name,
        &format!(
            "perl -e 'use Fcntl qw(:flock); open(F, \">>\", $ARGV[0]) or die; print flock(F, LOCK_SH|LOCK_NB) ? \"free\\n\" : \"held\\n\"' '{}' >> '{}'\n{then}",
            s(&h.home.root().join("house.lock")),
            s(log)
        ),
    )
}

/// The runs of `free` and `held` in `log`, one word each.
fn turns(log: &Path) -> Vec<String> {
    let mut all: Vec<String> = fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect();
    all.dedup();
    all
}

/// A second cook, `r-c2`, with its own worktree of merged work and build
/// output, moved to the trash beside the first.
fn two_trashed(h: &House) {
    h.trashed();
    let wt = h.dir.join("wt2");
    sh(&h.root, &["worktree", "add", "-qb", "cook2", s(&wt)]);
    write(&wt.join("target/debug/acme"), "x\n");
    write(&wt.join(".kr-report.md"), "Outcome: done\n");
    let mut m = h.load("r-c1");
    m.id = task_id("r-c2");
    m.worktree = Some(wt);
    m.branch = Some("cook2".into());
    m.released_at = None;
    m.extra.clear();
    h.save(&m);
    let washed = super::super::run_in(
        &h.home,
        &rex(&h.dir),
        true,
        &["r-c2".into()],
        false,
        &|_| crate::code_host::CodeHost::Local { name: "app".into() },
    )
    .unwrap_or_else(|e| unreachable!("{e}"));
    assert!(
        matches!(washed.as_slice(), [super::super::Washed::Released { .. }]),
        "{washed:?}"
    );
}

#[test]
fn emptying_holds_the_house_lock_for_one_entry_at_a_time() {
    let h = House::new(false);
    two_trashed(&h);
    let (_, token) = h.preview_with_token();
    // Git runs this program each time it reads a worktree's status.
    let log = h.dir.join("locks");
    let hook = lock_probe(&h, "fsmonitor", &log, "exit 1");
    sh(&h.root, &["config", "core.fsmonitor", s(&hook)]);
    let (rows, _) = empty_in(&h.home, Some(&token), &[]).unwrap_or_else(|e| unreachable!("{e}"));
    assert!(
        rows.iter()
            .all(|r| r.outcome == Outcome::Done(Action::Empty)),
        "{}",
        ledger(&rows)
    );
    assert_eq!(rows.len(), 2);
    // Judged and measured free, removed held, for each entry in turn.
    assert_eq!(turns(&log), ["free", "held", "free", "held"]);
}

#[test]
fn trimming_holds_the_house_lock_for_one_worktree_at_a_time() {
    let h = House::new(false);
    two_trashed(&h);
    let log = h.dir.join("locks");
    let cargo = lock_probe(
        &h,
        "probing-cargo",
        &log,
        &format!("exec '{}' \"$@\"", s(&h.cargo)),
    );
    let (_, token) = trim_in(&h.home, &cargo, None, &[]).unwrap_or_else(|e| unreachable!("{e}"));
    let _ = fs::remove_file(&log);
    let (rows, _) =
        trim_in(&h.home, &cargo, Some(&token), &[]).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(rows.len(), 2);
    assert!(
        rows.iter()
            .all(|r| r.outcome == Outcome::Done(Action::Trim)),
        "{}",
        ledger(&rows)
    );
    assert_eq!(turns(&log), ["free", "held", "free", "held"]);
}
