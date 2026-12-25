//! The per-commit check: a fast command `kitchn land` runs on every commit
//! of a branch before the pass, so a commit that is not formatted or does
//! not build is named by a machine, not looked for in diffs; and
//! `kitchn land <task> --commits`, with which a cook runs it and the other
//! checks landing makes itself.

use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex, PoisonError};
use std::time::Instant;

use anyhow::{Context, Result};
use kitchn_core::{Home, TaskMeta};

use super::{
    Checks, ChecksPassed, Env, NotPassed, Policy, Run, Scratch, docs, git, is_ancestor, shell,
    short,
};

/// The check of a Rust repository that sets none.
pub const RUST: &str = "cargo fmt --all --check && cargo check --all-targets -q";

/// The command for the checkout `dir`: the project's `setting` (a blank one
/// turns the check off), else [`RUST`] when it has a `Cargo.toml`.
fn command_for(dir: &Path, setting: Option<&str>) -> Option<String> {
    match setting.map(str::trim) {
        Some("") => None,
        Some(set) => Some(set.to_owned()),
        None => dir.join("Cargo.toml").is_file().then(|| RUST.to_owned()),
    }
}

/// How many commits [`Checks::commits`] checked, and how: not those with no
/// check to run (no setting, and no `Cargo.toml`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Passed {
    /// It ran on these now.
    pub(super) ran: usize,
    /// It had passed on these trees before.
    pub(super) cached: usize,
    /// These change only documents, which [`RUST`] does not read.
    pub(super) documents: usize,
}

/// A few checkouts that the branches of one landing take in turn, each with
/// its build output: a commit builds only what changed since the one
/// checked before it there, whichever branch that was on. Removed, build
/// output included, when dropped.
pub(super) struct Checkouts {
    root: PathBuf,
    /// Those no branch is in, the last used on top: it has the most built.
    free: Mutex<Vec<Checkout>>,
    back: Condvar,
}

/// One of [`Checkouts`]; made when a branch first needs it.
#[derive(Default)]
struct Checkout {
    dir: PathBuf,
    scratch: Option<Scratch>,
}

/// A checkout one branch has for itself, given back when dropped.
struct Taken<'a> {
    from: &'a Checkouts,
    checkout: Checkout,
}

impl Checkouts {
    /// `count` checkouts below `root`, for branches of one repository.
    pub(super) fn new(root: PathBuf, count: usize) -> Self {
        let free = (0..count)
            .rev()
            .map(|n| Checkout {
                dir: root.join(n.to_string()),
                scratch: None,
            })
            .collect();
        Self {
            root,
            free: Mutex::new(free),
            back: Condvar::new(),
        }
    }

    /// A free checkout, waiting for one: whoever has it is held to the
    /// landing's deadline.
    fn take(&self) -> Taken<'_> {
        let mut free = self.free.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if let Some(checkout) = free.pop() {
                return Taken {
                    from: self,
                    checkout,
                };
            }
            free = self.back.wait(free).unwrap_or_else(PoisonError::into_inner);
        }
    }
}

impl Drop for Checkouts {
    fn drop(&mut self) {
        self.free
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl Drop for Taken<'_> {
    fn drop(&mut self) {
        self.from
            .free
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(std::mem::take(&mut self.checkout));
        self.from.back.notify_one();
    }
}

impl Checkout {
    /// The checkout, for a branch of the repository at `repo` whose first
    /// commit is `sha`: nothing of the branch before it is left but `target`.
    fn enter(&mut self, repo: &Path, sha: &str) -> Result<&Scratch> {
        let scratch = match self.scratch.take() {
            Some(s) => {
                git(&s.dir, &[], &["clean", "-ffdxq", "-e", "/target"])?;
                s
            }
            None => Scratch::new(repo, &self.dir.join("tree"), sha)?,
        };
        Ok(self.scratch.insert(scratch))
    }
}

impl Checks<'_> {
    /// Runs the per-commit check on each of `commits` (full hashes, oldest
    /// first) in one of `checkouts`, which moves from commit to commit, its
    /// ignored build output kept between them. [`RUST`] builds in a folder
    /// beside it, whatever the repository ignores, and skips a
    /// commit of documents. A pass is kept by the commit's tree, as [`Checks::repository`]'s is. Stops at the first
    /// commit that does not pass, naming it.
    pub(super) fn commits(
        &self,
        checkouts: &Checkouts,
        commits: &[&str],
        setting: Option<&str>,
    ) -> std::result::Result<Passed, NotPassed> {
        let mut passed = Passed::default();
        let Some(first) = commits.first() else {
            return Ok(passed);
        };
        let could_not = |sha: &str, e: &anyhow::Error| {
            NotPassed::Unknown(format!(
                "the commit check could not run on {}: {e:#}",
                short(sha)
            ))
        };
        let log = self.home.task_dir(self.task).join("commit-check.log");
        let mut taken = checkouts.take();
        let target = taken.checkout.dir.join("target");
        let scratch = taken
            .checkout
            .enter(self.wt, first)
            .map_err(|e| could_not(first, &e))?;
        for sha in commits {
            let subject = move_to(&scratch.dir, sha).map_err(|e| could_not(sha, &e))?;
            let Some(command) = command_for(&scratch.dir, setting) else {
                continue;
            };
            if setting.is_none()
                && docs::only(&scratch.dir, None, sha).map_err(|e| could_not(sha, &e))?
            {
                passed.documents = passed.documents.saturating_add(1);
                continue;
            }
            let what = format!("the commit check ({command})");
            let (cmd, said) = shell(&command);
            let run = Run {
                what: &what,
                cmd,
                said,
                log: &log,
                set: setting
                    .is_none()
                    .then_some(("CARGO_TARGET_DIR", target.as_os_str())),
                build: setting.is_none().then_some(target.as_path()),
            };
            match self.run_in(scratch, sha, run) {
                Ok(ChecksPassed::Ran) => passed.ran = passed.ran.saturating_add(1),
                Ok(ChecksPassed::Cached(_)) => passed.cached = passed.cached.saturating_add(1),
                Err(NotPassed::Failed(why)) => {
                    return Err(NotPassed::Failed(format!(
                        "{} {subject}: {why}",
                        short(sha)
                    )));
                }
                Err(e @ NotPassed::Unknown(_)) => return Err(e),
            }
        }
        Ok(passed)
    }
}

/// Moves the checkout `dir` to `sha`, with no file left that the commit
/// neither holds nor ignores; the commit's subject.
fn move_to(dir: &Path, sha: &str) -> Result<String> {
    git(dir, &[], &["checkout", "-q", "--detach", "--force", sha])?;
    git(dir, &[], &["clean", "-ffdq"])?;
    Ok(git(dir, &[], &["log", "-1", "--format=%s", sha])?
        .trim()
        .to_owned())
}

/// `kitchn land <task> --commits`: every check landing makes itself before
/// the pass ([`super::fixed_checks`]), on `cook`'s branch as it is, reviewed
/// or not, for landing on `onto` (default: its base). Pushes nothing, runs
/// no agent, and records nothing but the per-commit passes. The line to
/// print and report; `Err` inside is each reason it would not land.
///
/// # Errors
/// When the branch cannot be read, origin does not answer or has no such
/// branch, or a check cannot run.
pub(super) fn check_branch(
    home: &Home,
    cook: &TaskMeta,
    onto: Option<&str>,
    policy: &Policy,
    git_env: &Env,
) -> Result<std::result::Result<String, Vec<String>>> {
    let id = &cook.id;
    let (wt, branch) = super::checkout_of(cook)?;
    let onto = super::target_branch(cook, onto)?;
    let origin = super::batch::look(&wt, &onto, git_env, policy.until, &[branch.as_str()])?;
    let target = origin
        .target
        .as_deref()
        .with_context(|| format!("origin has no branch {onto}"))?;
    let checkouts = Checkouts::new(home.task_dir(id).join("commit-check"), 1);
    let checked = super::fixed_checks(home, policy, cook, &origin, target, None, &checkouts)?;
    let (c, passed) = match checked {
        Ok(done) => done,
        Err(why) => return Ok(Err(why)),
    };
    let behind = !is_ancestor(&wt, target, &c.head)?;
    if behind {
        // As the batch does it, so a conflict is known before landing.
        let scratch = Scratch::new(&wt, &home.task_dir(id).join("commit-rebase"), &c.head)?;
        let left = policy.until.saturating_duration_since(Instant::now());
        let who = crate::identity::rewrite_env(home, &scratch.dir);
        let rebased = crate::rebase::replay(
            &scratch.dir,
            &c.head,
            target,
            left,
            &who,
            crate::rebase::Sign::Never,
        )?;
        if let Err(why) = rebased {
            return Ok(Err(vec![format!(
                "{} is behind origin/{onto} ({}) and does not rebase onto it: {why}",
                short(&c.own),
                short(target)
            )]));
        }
    }
    let own = short(&c.own);
    if c.commits.is_empty() {
        return Ok(Ok(format!(
            "{id} at {own}: no commits to land on origin/{onto}"
        )));
    }
    let built = passed.ran.saturating_add(passed.cached);
    let per_commit = if built == 0 && passed.documents > 0 {
        "no commit check needed: only documents change".to_owned()
    } else if built == 0 {
        "no commit check to run: set commitCheckCommand (kitchn config edit), or have a Cargo.toml"
            .to_owned()
    } else {
        format!(
            "commit check passed on {built} ({} already known{})",
            passed.cached,
            if passed.documents == 0 {
                String::new()
            } else {
                format!("; {} of documents only skipped", passed.documents)
            }
        )
    };
    Ok(Ok(format!(
        "{id} at {own}: {} pass landing's fixed checks for origin/{onto}{}; {per_commit}",
        super::commits_said(c.commits.len()),
        if behind {
            " (behind it: landing rebases them)"
        } else {
            ""
        },
    )))
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use super::super::Outcome;
    use super::super::tests::{Kit, counted, land_in, later, plain_env, policy, runs_in, stand_in};
    use super::*;

    const WHY: &str = "\n\nShoppers asked for it.";

    /// A kit whose branch has three commits, the second one broken: it
    /// holds a file the check refuses, and the third removes it again.
    fn broken_in_the_middle() -> (Kit, String) {
        let k = Kit::new();
        let bad = k.commit("bad.txt", "bad\n", &format!("feat(shop): add a shelf{WHY}"));
        super::super::tests::sh(&k.wt, &["rm", "-q", "bad.txt"]);
        k.commit(
            "good.txt",
            "good\n",
            &format!("feat(shop): add a lamp{WHY}"),
        );
        k.reviewed();
        (k, bad)
    }

    fn land(k: &Kit, commit_check: Option<&str>) -> (Outcome, bool) {
        let cook = k
            .home
            .load(&k.cook.id)
            .unwrap_or_else(|e| unreachable!("{e}"));
        let mut judged = false;
        let out = land_in(
            &k.home,
            &cook,
            None,
            false,
            &Policy {
                commit_check: commit_check.map(str::to_owned),
                ..policy()
            },
            &[],
            |_, _| {
                judged = true;
                Ok("Verdict: pass".into())
            },
        )
        .unwrap_or_else(|e| unreachable!("{e:#}"));
        (out, judged)
    }

    #[test]
    fn a_broken_commit_is_named_before_the_pass_though_the_tip_is_fine() {
        let (k, bad) = broken_in_the_middle();
        let before = k.remote_main();
        let (out, judged) = land(
            &k,
            Some("test ! -f bad.txt || { echo SHELF-BROKEN; exit 1; }"),
        );
        let Outcome::Refused(why) = &out else {
            unreachable!("{out:?}")
        };
        let [why] = why.as_slice() else {
            unreachable!("{why:?}")
        };
        assert!(
            why.starts_with(&format!("{} feat(shop): add a shelf: ", short(&bad))),
            "{why}"
        );
        assert!(why.ends_with("\nSHELF-BROKEN"), "{why}");
        assert!(!judged, "the pass never ran");
        assert_eq!(k.remote_main(), before);
        // Its control: a check every commit passes lands the branch.
        let (out, judged) = land(&k, Some("test -f basket.txt"));
        assert!(matches!(out, Outcome::Landed(_)), "{out:?}");
        assert!(judged);
    }

    #[test]
    fn a_check_that_cannot_run_is_an_error_not_a_refusal() {
        let (k, _) = broken_in_the_middle();
        let before = k.remote_main();
        let cook = k
            .home
            .load(&k.cook.id)
            .unwrap_or_else(|e| unreachable!("{e}"));
        // A file where its checkouts go: git cannot make one.
        let dir = k.home.task_dir(&k.cook.id).join("land-commits");
        std::fs::write(&dir, "").unwrap_or_else(|e| unreachable!("{e}"));
        let r = land_in(
            &k.home,
            &cook,
            None,
            false,
            &Policy {
                commit_check: Some("true".into()),
                ..policy()
            },
            &[],
            |_, _| unreachable!("the pass never runs"),
        );
        assert!(
            r.as_ref()
                .is_err_and(|e| e.to_string().contains("the commit check could not run")),
            "{r:?}"
        );
        assert_eq!(k.remote_main(), before);
    }

    #[test]
    fn each_tree_is_checked_once() {
        let (k, _) = broken_in_the_middle();
        let (command, count) = counted(&k);
        let list = super::super::tests::sh(&k.wt, &["rev-list", "--reverse", "main..cook"]);
        let commits: Vec<&str> = list.lines().collect();
        let env = plain_env();
        let checks = Checks {
            home: &k.home,
            task: &k.cook.id,
            wt: &k.wt,
            env: &env,
            sandbox: &stand_in(),
            until: later(),
        };
        let root = k.home.root().join("checkouts");
        let checkouts = Checkouts::new(root.clone(), 1);
        assert_eq!(
            checks.commits(&checkouts, &commits, Some(&command)),
            Ok(Passed {
                ran: 3,
                ..Passed::default()
            })
        );
        assert_eq!(
            checks.commits(&checkouts, &commits, Some(&command)),
            Ok(Passed {
                cached: 3,
                ..Passed::default()
            })
        );
        assert_eq!(runs_in(&count), 3);
        assert_eq!(
            checks.commits(&checkouts, &[], Some(&command)),
            Ok(Passed::default())
        );
        assert!(root.exists());
        drop(checkouts);
        assert!(!root.exists(), "the checkouts are removed");
        let list = super::super::tests::sh(&k.wt, &["worktree", "list"]);
        assert_eq!(list.lines().count(), 1, "{list}");
    }

    #[test]
    fn a_branch_finds_the_build_output_of_the_one_before_and_nothing_else() {
        let k = Kit::new();
        k.commit(
            ".gitignore",
            "target/\nleft.txt\n",
            &format!("chore: ignore the build{WHY}"),
        );
        let one = k.head();
        let two = k.commit("lamp.txt", "a lamp\n", &format!("feat: add a lamp{WHY}"));
        let env = plain_env();
        let checks = Checks {
            home: &k.home,
            task: &k.cook.id,
            wt: &k.wt,
            env: &env,
            sandbox: &stand_in(),
            until: later(),
        };
        let checkouts = Checkouts::new(k.home.root().join("checkouts"), 2);
        let ran = Ok(Passed {
            ran: 1,
            ..Passed::default()
        });
        let build = "test ! -e target && mkdir target && touch left.txt";
        assert_eq!(checks.commits(&checkouts, &[&one], Some(build)), ran);
        // With two to choose from, the next takes the one that has it.
        let next = "test -d target && test ! -e left.txt && test -f lamp.txt";
        assert_eq!(checks.commits(&checkouts, &[&two], Some(next)), ran);
        // A failure leaves the checkout fit for the next one.
        let dirty = "echo x > lamp.txt; touch stray.txt; exit 1";
        assert!(matches!(
            checks.commits(&checkouts, &[&two], Some(dirty)),
            Err(NotPassed::Failed(_))
        ));
        let clean = "test -d target && test ! -e lamp.txt && test ! -e stray.txt";
        assert_eq!(checks.commits(&checkouts, &[&one], Some(clean)), ran);
    }

    #[test]
    fn the_built_in_check_builds_beside_the_checkout_whatever_the_caller_set() {
        let k = Kit::new();
        let sha = k.commit("Cargo.toml", "", &format!("build: add a crate{WHY}"));
        let bin = k.remote.with_file_name("bin");
        std::fs::create_dir_all(&bin).unwrap_or_else(|e| unreachable!("{e}"));
        let seen = k.home.root().join("seen");
        crate::test_exe::write(
            &bin.join("cargo"),
            &format!(
                "#!/bin/sh\necho \"$CARGO_TARGET_DIR\" >> '{}'\n",
                seen.display()
            ),
        );
        let env: Vec<_> = [
            ("PATH", format!("{}:/usr/bin:/bin", bin.display())),
            ("HOME", k.wt.display().to_string()),
            ("CARGO_TARGET_DIR", "/elsewhere".to_owned()),
        ]
        .into_iter()
        .map(|(n, v)| (n.into(), v.into()))
        .collect();
        let checks = Checks {
            home: &k.home,
            task: &k.cook.id,
            wt: &k.wt,
            env: &env,
            sandbox: &stand_in(),
            until: later(),
        };
        let root = k.home.root().join("checkouts");
        let checkouts = Checkouts::new(root.clone(), 1);
        assert!(checks.commits(&checkouts, &[&sha], None).is_ok());
        let ours = root.join("0/target").display().to_string();
        let said = std::fs::read_to_string(&seen).unwrap_or_default();
        assert_eq!(
            said.lines().collect::<Vec<_>>(),
            [&ours, &ours],
            "fmt, check"
        );
        // The project's own command builds where it says, not the caller.
        let own = "test -z \"${CARGO_TARGET_DIR+x}\"";
        assert!(checks.commits(&checkouts, &[&sha], Some(own)).is_ok());
    }

    /// A kit with a commit of a Rust project and one after it, and the
    /// environment of a check whose `cargo` makes a missing build folder as
    /// the real one does: through a temporary folder beside it.
    fn built_by_cargo() -> (Kit, [String; 2], Vec<(OsString, OsString)>) {
        let k = Kit::new();
        let one = k.commit("Cargo.toml", "", &format!("build: add a crate{WHY}"));
        let two = k.commit("lamp.rs", "", &format!("feat: add a lamp{WHY}"));
        let bin = k.remote.with_file_name("bin");
        std::fs::create_dir_all(&bin).unwrap_or_else(|e| unreachable!("{e}"));
        crate::test_exe::write(
            &bin.join("cargo"),
            r#"#!/bin/sh
if ! test -d "$CARGO_TARGET_DIR"; then
    made=$(mktemp -d "${CARGO_TARGET_DIR}XXXXXX") || exit 101
    mv "$made" "$CARGO_TARGET_DIR" || exit 101
fi
echo x > "$CARGO_TARGET_DIR/built"
"#,
        );
        let env = vec![
            (
                "PATH".into(),
                format!("{}:/usr/bin:/bin", bin.display()).into(),
            ),
            ("HOME".into(), k.wt.clone().into()),
        ];
        (k, [one, two], env)
    }

    #[test]
    fn the_built_in_check_has_its_build_folder_in_the_real_sandbox() {
        let (k, [one, two], env) = built_by_cargo();
        let checks = Checks {
            home: &k.home,
            task: &k.cook.id,
            wt: &k.wt,
            env: &env,
            sandbox: Path::new(crate::sandbox::SEATBELT),
            until: later(),
        };
        let root = k.home.root().join("checkouts");
        let checkouts = Checkouts::new(root.clone(), 1);
        assert!(!root.exists(), "nothing made its build folder before");
        let checked = checks.commits(&checkouts, &[&one, &two], None);
        if !crate::sandbox::tests::can_apply() {
            assert!(
                matches!(&checked, Err(NotPassed::Unknown(w)) if w.contains("the sandbox could not be applied")),
                "{checked:?}"
            );
            return;
        }
        assert_eq!(
            checked,
            Ok(Passed {
                ran: 2,
                ..Passed::default()
            })
        );
        assert!(root.join("0/target/built").is_file());
        drop(checkouts);
        assert!(!root.exists(), "the build folder goes with the checkouts");
    }

    #[test]
    fn a_build_folder_that_cannot_be_made_is_not_a_failed_commit() {
        let (k, [one, _], env) = built_by_cargo();
        let checks = Checks {
            home: &k.home,
            task: &k.cook.id,
            wt: &k.wt,
            env: &env,
            sandbox: &stand_in(),
            until: later(),
        };
        let root = k.home.root().join("checkouts");
        let target = root.join("0/target");
        let elsewhere = k.remote.with_file_name("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap_or_else(|e| unreachable!("{e}"));
        let link = |to: &Path| std::os::unix::fs::symlink(to, &target);
        let in_the_way: [(&str, &dyn Fn() -> std::io::Result<()>); 3] = [
            ("a file", &|| std::fs::write(&target, "")),
            ("a link to a folder", &|| link(&elsewhere)),
            ("a link to nothing", &|| link(&elsewhere.join("gone"))),
        ];
        for (what, put) in in_the_way {
            let checkouts = Checkouts::new(root.clone(), 1);
            std::fs::create_dir_all(root.join("0")).unwrap_or_else(|e| unreachable!("{e}"));
            put().unwrap_or_else(|e| unreachable!("{what}: {e}"));
            let checked = checks.commits(&checkouts, &[&one], None);
            assert!(
                matches!(&checked, Err(NotPassed::Unknown(w))
                    if w.contains("could not run") && w.contains("is not a folder")),
                "{what}: {checked:?}"
            );
            drop(checkouts);
            assert!(!root.exists(), "{what} goes with the checkouts");
            let left = std::fs::read_dir(&elsewhere).map(Iterator::count);
            assert_eq!(left.ok(), Some(0), "{what}: nothing was followed");
        }
    }

    #[test]
    fn the_built_in_check_skips_commits_of_documents_only() {
        let k = Kit::new();
        let code = k.commit("Cargo.toml", "", &format!("build: add a crate{WHY}"));
        let docs = k.commit("README.md", "hours\n", &format!("docs: add the hours{WHY}"));
        let bin = k.remote.with_file_name("bin");
        std::fs::create_dir_all(&bin).unwrap_or_else(|e| unreachable!("{e}"));
        // A build that fails: it must not run for the documents.
        crate::test_exe::write(&bin.join("cargo"), "#!/bin/sh\nexit 7\n");
        let policy = |setting: Option<&str>| Policy {
            commit_check: setting.map(str::to_owned),
            env: vec![
                (
                    "PATH".into(),
                    format!("{}:/usr/bin:/bin", bin.display()).into(),
                ),
                ("HOME".into(), k.wt.clone().into()),
            ],
            ..policy()
        };
        let run = |setting| {
            check_branch(&k.home, &k.cook, None, &policy(setting), &[])
                .unwrap_or_else(|e| unreachable!("{e:#}"))
        };
        let why = run(None).err().unwrap_or_default();
        assert!(
            why.len() == 1 && why[0].starts_with(short(&code)),
            "{why:?}"
        );
        super::super::tests::sh(&k.wt, &["push", "-q", "origin", &format!("{code}:main")]);
        let said = run(None).unwrap_or_else(|e| unreachable!("{e:?}"));
        assert!(
            said.ends_with("1 commit pass landing's fixed checks for origin/main; no commit check needed: only documents change"),
            "{said}"
        );
        // The project's own check runs on every commit: it may read them.
        let why = run(Some("test ! -f README.md")).err().unwrap_or_default();
        assert!(
            why.len() == 1 && why[0].starts_with(short(&docs)),
            "{why:?}"
        );
    }

    #[test]
    fn no_more_branches_than_checkouts_are_checked_at_once() {
        let checkouts = Checkouts::new(PathBuf::from("/nonexistent/kr"), 2);
        let (one, two) = (checkouts.take(), checkouts.take());
        assert_ne!(one.checkout.dir, two.checkout.dir);
        let (send, got) = std::sync::mpsc::channel();
        std::thread::scope(|s| {
            s.spawn(|| {
                let third = checkouts.take();
                let _ = send.send(third.checkout.dir.clone());
            });
            assert!(got.try_recv().is_err(), "both are taken");
            let freed = one.checkout.dir.clone();
            drop(one);
            assert_eq!(got.recv().ok(), Some(freed));
        });
    }

    #[test]
    fn a_project_without_cargo_or_a_setting_has_no_commit_check() {
        let d = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(command_for(d.path(), None), None);
        assert_eq!(
            command_for(d.path(), Some(" make fast ")).as_deref(),
            Some("make fast")
        );
        std::fs::write(d.path().join("Cargo.toml"), "").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(command_for(d.path(), None).as_deref(), Some(RUST));
        assert_eq!(command_for(d.path(), Some("")), None, "turned off");
    }

    #[test]
    fn a_cook_checks_its_own_commits_without_landing() {
        let (k, bad) = broken_in_the_middle();
        let before = k.remote_main();
        let with = |setting: Option<&str>| Policy {
            commit_check: setting.map(str::to_owned),
            ..policy()
        };
        let run = |setting: Option<&str>| {
            check_branch(&k.home, &k.cook, None, &with(setting), &[])
                .unwrap_or_else(|e| unreachable!("{e:#}"))
        };
        let said = run(Some("true")).unwrap_or_else(|e| unreachable!("{e:?}"));
        assert!(
            said.contains(
                "3 commits pass landing's fixed checks for origin/main; commit check passed on 3"
            ),
            "{said}"
        );
        let why = run(Some("test ! -f bad.txt")).err().unwrap_or_default();
        assert!(why.len() == 1 && why[0].starts_with(short(&bad)), "{why:?}");
        let none = run(None).unwrap_or_else(|e| unreachable!("{e:?}"));
        assert!(none.contains("no commit check to run"), "{none}");
        assert_eq!(k.remote_main(), before);
        assert!(
            check_branch(&k.home, &k.cook, Some("gone"), &with(None), &[]).is_err(),
            "a branch origin does not have"
        );
    }

    #[test]
    fn a_cook_hears_all_that_landing_would_refuse() {
        use super::super::tests::sh;
        let k = Kit::new();
        let check = |cook: &TaskMeta| {
            let policy = Policy {
                deny_names: vec!["Acme".into()],
                ..policy()
            };
            check_branch(&k.home, cook, None, &policy, &[])
                .unwrap_or_else(|e| unreachable!("{e:#}"))
        };
        assert!(check(&k.cook).is_ok(), "its control");
        let token = format!("ghp_{}", "a1".repeat(18));
        sh(&k.wt, &["config", "commit.gpgsign", "true"]);
        std::fs::write(k.wt.join("key.txt"), token).unwrap_or_else(|e| unreachable!("{e}"));
        sh(&k.wt, &["add", "key.txt"]);
        sh(
            &k.wt,
            &[
                "commit",
                "-q",
                "--author=Someone <else@acme.test>",
                "-m",
                "Add the acme key",
            ],
        );
        k.reviewed();
        let bad = short(&k.head()).to_owned();
        let why = check(&k.cook).err().unwrap_or_default();
        for want in [
            "is by Someone <else@acme.test>, not t <t@t>",
            "not a Conventional Commit",
            "names \"Acme\"",
            "looks like a GitHub token",
        ] {
            assert!(
                why.iter().any(|w| w.starts_with(&bad) && w.contains(want)),
                "{want}: {why:?}"
            );
        }
        // Not reviewed nor signed yet is no reason; landing gives the same
        // ones, and refuses what is not signed.
        let landed = {
            let cook = k
                .home
                .load(&k.cook.id)
                .unwrap_or_else(|e| unreachable!("{e}"));
            let policy = Policy {
                deny_names: vec!["Acme".into()],
                ..policy()
            };
            let out = land_in(&k.home, &cook, None, false, &policy, &[], |_, _| {
                unreachable!("the pass never runs")
            });
            out.unwrap_or_else(|e| unreachable!("{e:#}"))
        };
        let Outcome::Refused(landed) = landed else {
            unreachable!("{landed:?}")
        };
        let (unsigned, same): (Vec<_>, Vec<_>) = landed
            .into_iter()
            .partition(|w| w.contains("is not signed"));
        assert_eq!(same, why);
        assert_eq!(unsigned.len(), 2, "each of its commits: {unsigned:?}");
    }

    #[test]
    fn a_branch_behind_its_target_passes_only_if_landing_can_rebase_it() {
        let check = |k: &Kit| {
            check_branch(&k.home, &k.cook, None, &policy(), &[])
                .unwrap_or_else(|e| unreachable!("{e:#}"))
        };
        let k = Kit::new();
        k.main_moves("news.txt", "news\n");
        let said = check(&k).unwrap_or_else(|e| unreachable!("{e:?}"));
        assert!(said.contains("landing rebases them"), "{said}");
        // Its commits on origin cannot be rebased.
        super::super::tests::sh(&k.wt, &["push", "-q", "origin", "cook"]);
        let why = check(&k).err().unwrap_or_default();
        assert!(
            why.len() == 1 && why[0].contains("cannot be rebased"),
            "{why:?}"
        );
        let k = Kit::new();
        k.main_moves("basket.txt", "their basket\n");
        let why = check(&k).err().unwrap_or_default();
        assert!(
            why.len() == 1 && why[0].contains("conflicts in basket.txt"),
            "{why:?}"
        );
    }

    #[test]
    fn a_cook_hears_that_its_base_was_taken_out_of_the_target() {
        let (k, a, _) = super::super::tests::target_replaced(false);
        let why = check_branch(&k.home, &k.cook, None, &policy(), &[])
            .unwrap_or_else(|e| unreachable!("{e:#}"))
            .err()
            .unwrap_or_default();
        assert!(
            why.len() == 1 && why[0].contains(&format!("no longer has {}", short(&a))),
            "{why:?}"
        );
    }

    #[test]
    fn what_is_pushed_is_asked_of_origin_as_landing_does() {
        use super::super::tests::sh;
        let k = Kit::new();
        sh(&k.wt, &["push", "-q", "origin", "cook"]);
        // Never fetched, as a push from another clone leaves it.
        sh(&k.wt, &["update-ref", "-d", "refs/remotes/origin/cook"]);
        k.commit(
            "basket.txt",
            "a bigger basket\n",
            "fixup! feat(shop): add the basket",
        );
        k.reviewed();
        let checked = check_branch(&k.home, &k.cook, None, &policy(), &[])
            .unwrap_or_else(|e| unreachable!("{e:#}"));
        let why = checked.err().unwrap_or_default();
        assert!(
            why.len() == 1 && why[0].contains("not pushed yet"),
            "{why:?}"
        );
        sh(&k.wt, &["update-ref", "-d", "refs/remotes/origin/cook"]);
        let (landed, judged) = land(&k, None);
        assert_eq!(landed, Outcome::Refused(why), "landing says the same");
        assert!(!judged);
        // An origin that does not answer is an error, not "nothing pushed".
        sh(&k.wt, &["remote", "set-url", "origin", "/no/such/remote"]);
        assert!(check_branch(&k.home, &k.cook, None, &policy(), &[]).is_err());
    }
}
