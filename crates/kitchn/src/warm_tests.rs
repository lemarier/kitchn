use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use kitchn_core::{Agent, Home, MarkedDone, Role, TaskId, TaskMeta};

use super::*;

fn ok<T, E: std::fmt::Display>(r: std::result::Result<T, E>) -> T {
    r.unwrap_or_else(|e| unreachable!("{e}"))
}

/// Runs git in `dir`, failing the test when it fails; its output.
fn git(dir: &Path, args: &[&str]) -> String {
    let out = ok(std::process::Command::new("git")
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "tag.gpgsign=false",
        ])
        .args(args)
        .current_dir(dir)
        .output());
    assert!(out.status.success(), "git {args:?} in {}", dir.display());
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// A repository `shop` with commits 0..=6: `src/lib.rs` changes in each,
/// `src/stable.rs` never.
struct Fx {
    _tmp: tempfile::TempDir,
    base: PathBuf,
    home: Home,
    main: PathBuf,
    commits: Vec<String>,
}

fn fixture() -> Fx {
    let tmp = ok(tempfile::tempdir());
    let base = ok(tmp.path().canonicalize());
    let home = Home::new(base.join("home"));
    let main = base.join("shop");
    ok(fs::create_dir_all(main.join("src")));
    git(&main, &["init", "-q"]);
    ok(fs::write(
        main.join("src/stable.rs"),
        "pub fn stable() {}\n",
    ));
    let commits = (0..=6)
        .map(|i| {
            ok(fs::write(main.join("src/lib.rs"), format!("// {i}\n")));
            git(&main, &["add", "."]);
            git(&main, &["commit", "-q", "-m", &format!("c{i}")]);
            git(&main, &["rev-parse", "HEAD"])
        })
        .collect();
    Fx {
        _tmp: tmp,
        base,
        home,
        main,
        commits,
    }
}

impl Fx {
    /// A detached worktree `name` at commit `n`.
    fn worktree(&self, name: &str, n: usize) -> PathBuf {
        let wt = self.base.join("wts").join(name);
        let path = wt.display().to_string();
        git(
            &self.main,
            &["worktree", "add", "-q", "--detach", &path, &self.commits[n]],
        );
        wt
    }

    /// A cook's record for `wt`, settled (marked done) or working.
    fn task(&self, id: &str, wt: &Path, settled: bool) {
        let meta = TaskMeta {
            id: ok(TaskId::new(id)),
            role: Role::Cook,
            repo: "o/shop".into(),
            root: self.main.clone(),
            worktree: Some(wt.to_path_buf()),
            agent: Agent::Claude,
            window: None,
            block: None,
            issue: None,
            pr: None,
            branch: None,
            subject: None,
            created_at: None,
            released_at: None,
            done: settled.then(|| MarkedDone {
                at: "2026-12-21T10:00:00Z".into(),
                why: "merged".into(),
            }),
            extra: std::collections::BTreeMap::new(),
        };
        ok(self.home.save(&meta));
    }

    /// A built worktree at commit `n` with a task record.
    fn source(&self, name: &str, n: usize, settled: bool) -> PathBuf {
        let wt = self.worktree(name, n);
        built(&wt);
        self.task(&format!("shop-{name}"), &wt, settled);
        wt
    }

    fn seed(&self, wt: &Path) -> Seeded {
        ok(seed(&self.home, wt, far_future(), copy_tree))
    }
}

/// Why `kept` was refused.
fn refusal(kept: anyhow::Result<PathBuf>) -> String {
    match kept {
        Ok(slot) => unreachable!("kept as {}", slot.display()),
        Err(e) => e.to_string(),
    }
}

/// `wt` with build output saying where it was built.
fn built(wt: &Path) {
    let debug = wt.join("target/debug");
    ok(fs::create_dir_all(debug.join("deps")));
    ok(fs::write(debug.join(".cargo-lock"), ""));
    ok(fs::write(
        debug.join("deps/libshop.rlib"),
        wt.display().to_string(),
    ));
}

fn far_future() -> SystemTime {
    SystemTime::now() + Duration::from_secs(3600)
}

/// A plain recursive copy, standing in for the file system's clone.
fn copy_tree(from: &Path, to: &Path) -> io::Result<()> {
    fs::create_dir(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let dest = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_tree(&entry.path(), &dest)?;
        } else {
            fs::copy(entry.path(), dest)?;
        }
    }
    Ok(())
}

fn built_at(wt: &Path) -> String {
    ok(fs::read_to_string(
        wt.join("target/debug/deps/libshop.rlib"),
    ))
}

/// Folders a clone was being made in, left in `wt`.
fn leftovers(wt: &Path) -> Vec<String> {
    ok(fs::read_dir(wt))
        .filter_map(std::result::Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(STAGING))
        .collect()
}

fn mtime(path: &Path) -> SystemTime {
    ok(ok(fs::metadata(path)).modified())
}

fn set_mtime(path: &Path, at: SystemTime) {
    ok(ok(File::open(path)).set_modified(at));
}

#[test]
fn the_nearest_settled_target_seeds_and_a_working_one_never_does() {
    let fx = fixture();
    let far = fx.source("far", 1, true);
    let near = fx.source("near", 5, true);
    // At the very commit, but its cook is still working.
    fx.source("busy", 6, false);
    let wt = fx.worktree("new", 6);
    match fx.seed(&wt) {
        Seeded::Cloned { from, commits, .. } => {
            assert_eq!((from, commits), (near.clone(), 1));
        }
        other @ Seeded::Skipped(_) => unreachable!("{other:?}"),
    }
    assert_eq!(built_at(&wt), near.display().to_string());
    assert_ne!(built_at(&wt), far.display().to_string());
    assert_eq!(leftovers(&wt), [] as [String; 0]);
}

#[test]
fn a_kept_seed_is_taken_before_a_worktree_as_near() {
    let fx = fixture();
    let near = fx.source("near", 5, true);
    let slot = ok(keep(&fx.home, &near, copy_tree));
    let config = ok(Config::load(&fx.home));
    assert_eq!(slot, fx.home.root().join("warm/shop/shop"));
    assert_eq!(slot, super::slot(&fx.home, &config, &fx.main));
    let kept: Kept = ok(serde_json::from_str(&ok(fs::read_to_string(
        slot.join(SOURCES),
    ))));
    assert_eq!(kept.commit, fx.commits[5]);
    assert!(kept.files.contains_key("src/stable.rs"));
    // The worktree keeps its own build output.
    assert!(near.join("target/debug/deps/libshop.rlib").is_file());
    let wt = fx.worktree("new", 6);
    match fx.seed(&wt) {
        Seeded::Cloned { from, commits, .. } => assert_eq!((from, commits), (slot, 1)),
        other @ Seeded::Skipped(_) => unreachable!("{other:?}"),
    }
    assert_eq!(built_at(&wt), near.display().to_string());
}

#[test]
fn without_a_warm_target_nothing_is_made() {
    let fx = fixture();
    // Settled, but never built.
    let bare = fx.worktree("bare", 5);
    fx.task("shop-bare", &bare, true);
    let wt = fx.worktree("new", 6);
    assert!(matches!(fx.seed(&wt), Seeded::Skipped(Skip::NoSource)));
    assert!(!wt.join("target").exists());
    assert_eq!(leftovers(&wt), [] as [String; 0]);
}

#[test]
fn a_worktree_with_build_output_is_left_alone() {
    let fx = fixture();
    fx.source("near", 5, true);
    let wt = fx.worktree("new", 6);
    built(&wt);
    assert!(matches!(fx.seed(&wt), Seeded::Skipped(Skip::HasTarget)));
    assert_eq!(built_at(&wt), wt.display().to_string());
}

#[test]
fn a_clone_the_file_system_refuses_leaves_nothing_and_copies_nothing() {
    let fx = fixture();
    fx.source("near", 5, true);
    let wt = fx.worktree("new", 6);
    let before = mtime(&wt.join("src/stable.rs"));
    // A clone that fails part way, as clonefile does on a full disk.
    let refused = |_: &Path, to: &Path| {
        fs::create_dir(to)?;
        Err(io::Error::from(io::ErrorKind::Unsupported))
    };
    let seeded = ok(seed(&fx.home, &wt, far_future(), refused));
    assert!(
        matches!(&seeded, Seeded::Skipped(Skip::CannotClone(e)) if e.kind() == io::ErrorKind::Unsupported),
        "{seeded:?}"
    );
    assert!(!wt.join("target").exists());
    assert_eq!(leftovers(&wt), [] as [String; 0]);
    assert_eq!(mtime(&wt.join("src/stable.rs")), before, "no mtime set");
}

#[test]
fn the_real_clone_is_a_clone_or_nothing() {
    use std::os::unix::fs::MetadataExt;
    let fx = fixture();
    let near = fx.source("near", 5, true);
    let wt = fx.worktree("new", 6);
    let seeded = ok(seed(&fx.home, &wt, far_future(), |from, to| {
        reflink_copy::reflink(from, to)
    }));
    let theirs = near.join("target/debug/deps/libshop.rlib");
    let mine = wt.join("target/debug/deps/libshop.rlib");
    match seeded {
        // APFS: its own files, no hard link into the source.
        Seeded::Cloned { .. } => {
            assert_eq!(ok(fs::metadata(&mine)).nlink(), 1);
            assert_eq!(ok(fs::metadata(&theirs)).nlink(), 1);
            ok(fs::write(&mine, "rebuilt"));
            assert_eq!(ok(fs::read_to_string(&theirs)), near.display().to_string());
        }
        // A file system that cannot clone: nothing, not a copy.
        Seeded::Skipped(Skip::CannotClone(_)) => {
            assert!(!wt.join("target").exists());
            assert_eq!(leftovers(&wt), [] as [String; 0]);
        }
        other @ Seeded::Skipped(_) => unreachable!("{other:?}"),
    }
}

#[test]
fn a_target_being_built_is_passed_over() {
    let fx = fixture();
    let far = fx.source("far", 2, true);
    let near = fx.source("near", 5, true);
    let build = ok(File::open(near.join("target/debug/.cargo-lock")));
    ok(build.lock());
    let wt = fx.worktree("new", 6);
    match fx.seed(&wt) {
        Seeded::Cloned { from, .. } => assert_eq!(from, far),
        other @ Seeded::Skipped(_) => unreachable!("{other:?}"),
    }
    let other_build = ok(File::open(far.join("target/debug/.cargo-lock")));
    ok(other_build.lock());
    let wt2 = fx.worktree("new2", 6);
    assert!(matches!(fx.seed(&wt2), Seeded::Skipped(Skip::Busy)));
    assert!(!wt2.join("target").exists());
}

#[test]
fn unchanged_files_take_the_source_mtime_and_others_keep_their_own() {
    let fx = fixture();
    let near = fx.source("near", 5, true);
    let long_ago = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    for f in ["src/stable.rs", "src/lib.rs"] {
        set_mtime(&near.join(f), long_ago);
    }
    let wt = fx.worktree("new", 6);
    let lib_before = mtime(&wt.join("src/lib.rs"));
    let Seeded::Cloned { synced, .. } = fx.seed(&wt) else {
        unreachable!("not cloned")
    };
    assert_eq!(synced, 1);
    assert_eq!(mtime(&wt.join("src/stable.rs")), long_ago);
    // c6 changed it: newer than the build, so Cargo rebuilds from it.
    assert_eq!(mtime(&wt.join("src/lib.rs")), lib_before);
}

#[test]
fn a_file_modified_in_the_source_keeps_its_mtime() {
    let fx = fixture();
    let near = fx.source("near", 6, true);
    // Built from an edit never committed: its build does not match c6's file.
    ok(fs::write(
        near.join("src/stable.rs"),
        "pub fn edited() {}\n",
    ));
    set_mtime(
        &near.join("src/stable.rs"),
        UNIX_EPOCH + Duration::from_secs(1_700_000_000),
    );
    let wt = fx.worktree("new", 6);
    let before = mtime(&wt.join("src/stable.rs"));
    let Seeded::Cloned { synced, .. } = fx.seed(&wt) else {
        unreachable!("not cloned")
    };
    assert_eq!(synced, 1, "only src/lib.rs");
    assert_eq!(mtime(&wt.join("src/stable.rs")), before);
}

#[test]
fn past_its_deadline_a_seed_sets_no_mtime() {
    let fx = fixture();
    fx.source("near", 6, true);
    let wt = fx.worktree("new", 6);
    let before = mtime(&wt.join("src/stable.rs"));
    let seeded = ok(seed(&fx.home, &wt, UNIX_EPOCH, copy_tree));
    assert!(
        matches!(seeded, Seeded::Cloned { synced: 0, .. }),
        "{seeded:?}"
    );
    assert_eq!(mtime(&wt.join("src/stable.rs")), before);
}

#[test]
fn concurrent_seeds_of_one_worktree_make_one_target() {
    let fx = fixture();
    let near = fx.source("near", 5, true);
    let wt = fx.worktree("new", 6);
    let slow = |from: &Path, to: &Path| {
        std::thread::sleep(Duration::from_millis(200));
        copy_tree(from, to)
    };
    let outcomes: Vec<Seeded> = std::thread::scope(|s| {
        let runs: Vec<_> = (0..2)
            .map(|_| {
                let home = Home::new(fx.home.root());
                let wt = wt.clone();
                s.spawn(move || ok(seed(&home, &wt, far_future(), slow)))
            })
            .collect();
        runs.into_iter()
            .map(|r| ok(r.join().map_err(|_| "panicked")))
            .collect()
    });
    let cloned = outcomes
        .iter()
        .filter(|o| matches!(o, Seeded::Cloned { .. }))
        .count();
    assert_eq!(cloned, 1, "{outcomes:?}");
    assert!(
        outcomes
            .iter()
            .any(|o| matches!(o, Seeded::Skipped(Skip::Lost | Skip::HasTarget))),
        "{outcomes:?}"
    );
    assert_eq!(built_at(&wt), near.display().to_string());
    assert!(
        !wt.join("target/target").exists(),
        "no clone inside the other"
    );
    assert_eq!(leftovers(&wt), [] as [String; 0]);
}

#[test]
fn concurrent_seeds_from_one_source_both_land() {
    let fx = fixture();
    let near = fx.source("near", 5, true);
    let wts = [fx.worktree("a", 6), fx.worktree("b", 6)];
    let outcomes: Vec<Seeded> = std::thread::scope(|s| {
        let runs: Vec<_> = wts
            .iter()
            .map(|wt| {
                let home = Home::new(fx.home.root());
                s.spawn(move || ok(seed(&home, wt, far_future(), copy_tree)))
            })
            .collect();
        runs.into_iter()
            .map(|r| ok(r.join().map_err(|_| "panicked")))
            .collect()
    });
    assert!(
        outcomes.iter().all(|o| matches!(o, Seeded::Cloned { .. })),
        "{outcomes:?}"
    );
    for wt in &wts {
        assert_eq!(built_at(wt), near.display().to_string());
    }
}

#[test]
fn keep_refuses_a_worktree_without_build_output_or_mid_build() {
    let fx = fixture();
    let bare = fx.worktree("bare", 5);
    let err = refusal(keep(&fx.home, &bare, copy_tree));
    assert!(err.contains("has no build output"), "{err}");
    let near = fx.source("near", 5, true);
    let build = ok(File::open(near.join("target/debug/.cargo-lock")));
    ok(build.lock());
    let err = refusal(keep(&fx.home, &near, copy_tree));
    assert!(err.contains("a build is running"), "{err}");
    assert!(!fx.home.root().join("warm/shop/shop").exists());
}

#[test]
fn keeping_again_replaces_the_seed() {
    let fx = fixture();
    let old = fx.source("old", 2, true);
    let new = fx.source("new", 5, true);
    let slot = ok(keep(&fx.home, &old, copy_tree));
    ok(keep(&fx.home, &new, copy_tree));
    assert_eq!(built_at(&slot), new.display().to_string());
    let kept: Kept = ok(serde_json::from_str(&ok(fs::read_to_string(
        slot.join(SOURCES),
    ))));
    assert_eq!(kept.commit, fx.commits[5]);
    let parent = ok(slot.parent().ok_or("no parent"));
    assert!(leftovers(parent).is_empty(), "the old seed is gone");
}

#[cfg(target_os = "macos")]
#[test]
fn a_kept_seed_is_free_again_while_a_child_shares_the_locks_of_its_making() {
    let fx = fixture();
    let near = fx.source("near", 5, true);
    let slot = fx.home.root().join("warm/shop/shop");
    let child = std::cell::RefCell::new(None);
    ok(keep(&fx.home, &near, |from, to| {
        *child.borrow_mut() = Some(crate::test_fd::share(&slot.with_extension("lock")));
        copy_tree(from, to)
    }));
    assert!(child.borrow().is_some(), "shared while it was kept");
    assert_eq!(ok(keep(&fx.home, &near, copy_tree)), slot);
}

#[test]
fn a_refused_source_leaves_no_mtime_for_the_next() {
    let fx = fixture();
    let near = fx.source("near", 6, true);
    let far = fx.source("far", 2, true);
    let long_ago = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    set_mtime(&near.join("src/lib.rs"), long_ago);
    let wt = fx.worktree("new", 6);
    let lib_before = mtime(&wt.join("src/lib.rs"));
    // The nearest is on a volume it cannot clone from.
    let clone = |from: &Path, to: &Path| {
        if from.starts_with(&near) {
            Err(io::Error::from(io::ErrorKind::CrossesDevices))
        } else {
            copy_tree(from, to)
        }
    };
    match ok(seed(&fx.home, &wt, far_future(), clone)) {
        Seeded::Cloned { from, synced, .. } => assert_eq!((from, synced), (far, 1)),
        other @ Seeded::Skipped(_) => unreachable!("{other:?}"),
    }
    // c6's src/lib.rs is not what far was built from: never near's mtime.
    assert_eq!(mtime(&wt.join("src/lib.rs")), lib_before);
}

#[test]
fn the_projects_warm_target_seeds_even_while_its_task_works() {
    let fx = fixture();
    fx.source("far", 2, true);
    let warm = fx.source("warm", 5, false);
    ok(fs::create_dir_all(fx.home.root()));
    let config = serde_json::json!({"projects": {"shop": {"warmTarget": warm}}});
    ok(fs::write(Config::path(&fx.home), config.to_string()));
    let wt = fx.worktree("new", 6);
    match fx.seed(&wt) {
        Seeded::Cloned { from, commits, .. } => assert_eq!((from, commits), (warm, 1)),
        other @ Seeded::Skipped(_) => unreachable!("{other:?}"),
    }
    // Another repository's worktree named there is not this one's seed.
    let other = fx.base.join("other");
    ok(fs::create_dir_all(&other));
    git(&other, &["init", "-q"]);
    git(&other, &["commit", "-q", "--allow-empty", "-m", "o"]);
    built(&other);
    let config = serde_json::json!({"projects": {"shop": {"warmTarget": other}}});
    ok(fs::write(Config::path(&fx.home), config.to_string()));
    let wt2 = fx.worktree("new2", 6);
    match fx.seed(&wt2) {
        Seeded::Cloned { from, commits, .. } => assert_eq!(commits, 4, "{}", from.display()),
        other @ Seeded::Skipped(_) => unreachable!("{other:?}"),
    }
}
