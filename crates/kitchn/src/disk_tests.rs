use std::cell::RefCell;
use std::collections::BTreeMap;
use std::process::Command;

use kitchn_core::{TaskId, TaskMeta};

use super::*;

/// An hour, in seconds.
const H: u64 = 3600;

/// A stand-in for Rex, the processes, the code host and origin.
#[derive(Default)]
struct Fake {
    disk: Option<Disk>,
    /// Task id → its state; a task not named is done.
    states: BTreeMap<String, TaskState>,
    /// Worktree → why it is held; `Err` when that cannot be read.
    held: BTreeMap<PathBuf, std::result::Result<String, String>>,
    ended: BTreeMap<String, Ended>,
    pushed: Vec<String>,
    told: RefCell<Vec<(PathBuf, String)>>,
    notified: RefCell<Vec<String>>,
    /// Calls to `held`, and what to do at the second one (the recheck
    /// under the lock).
    held_calls: RefCell<u32>,
    at_recheck: RefCell<Option<Box<dyn FnOnce()>>>,
}

impl Outside for Fake {
    fn disk(&self, _: &Home) -> Option<Disk> {
        self.disk
    }

    fn state(&self, _: &Home, m: &TaskMeta) -> Result<TaskState> {
        Ok(self
            .states
            .get(m.id.as_str())
            .cloned()
            .unwrap_or(TaskState::Done))
    }

    fn held(&self, _: &Home, _: &[TaskMeta], wt: &Path) -> Result<Option<String>> {
        *self.held_calls.borrow_mut() += 1;
        if *self.held_calls.borrow() == 2
            && let Some(act) = self.at_recheck.borrow_mut().take()
        {
            act();
        }
        match self.held.get(wt) {
            None => Ok(None),
            Some(Ok(why)) => Ok(Some(why.clone())),
            Some(Err(e)) => bail!("{e}"),
        }
    }

    fn ended(&self, m: &TaskMeta) -> Option<Ended> {
        self.ended.get(m.id.as_str()).copied()
    }

    fn pushed(&self, m: &TaskMeta) -> bool {
        self.pushed.iter().any(|p| p == m.id.as_str())
    }

    fn tell(&self, root: &Path, text: &str) -> Result<()> {
        self.told
            .borrow_mut()
            .push((root.to_path_buf(), text.to_owned()));
        Ok(())
    }

    fn notify(&self, _: &str, body: &str) {
        self.notified.borrow_mut().push(body.to_owned());
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.org"])
        .args([
            "-c",
            "init.defaultBranch=main",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(["-c", "tag.gpgsign=false"])
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap_or_else(|e| unreachable!("{e}"));
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn write(path: &Path, bytes: usize) {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).unwrap_or_else(|e| unreachable!("{e}"));
    }
    fs::write(path, vec![b'x'; bytes]).unwrap_or_else(|e| unreachable!("{e}"));
}

/// A scratch house: `<tmp>/home`, a repository `<tmp>/app` with a Rust
/// crate and a lockfile, and a `cargo` that logs each clean and empties
/// the target folder it is given.
struct House {
    _tmp: tempfile::TempDir,
    home: Home,
    root: PathBuf,
    cargo: PathBuf,
    log: PathBuf,
    /// When the fixtures were made, in seconds since 1970: a few seconds
    /// ahead, so a cook made after the house counts as made by then.
    made: u64,
}

impl House {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let base = fs::canonicalize(tmp.path()).unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(base.join("home"));
        fs::create_dir_all(home.root().join("worktrees/app"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let root = base.join("app");
        fs::create_dir_all(root.join("src")).unwrap_or_else(|e| unreachable!("{e}"));
        git(&root, &["init", "-q"]);
        fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(root.join("src/main.rs"), "fn main() {}\n")
            .unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(root.join("package-lock.json"), "{}\n").unwrap_or_else(|e| unreachable!("{e}"));
        git(&root, &["add", "."]);
        git(&root, &["commit", "-qm", "first"]);
        let log = base.join("cargo.log");
        let cargo = base.join("cargo");
        crate::test_exe::write(
            &cargo,
            &format!(
                "#!/bin/sh\ncase \"$1\" in\nmetadata) printf '{{\"target_directory\":\"%s/target\"}}' \"$PWD\" ;;\nclean) echo \"$PWD $*\" >> '{}'; rm -rf \"$3\" ;;\nesac\n",
                log.display()
            ),
        );
        Self {
            _tmp: tmp,
            home,
            root,
            cargo,
            log,
            made: now_secs() + 5,
        }
    }

    /// A protected cook for issue `issue`, done, in its own worktree
    /// holding `target_bytes` of build output, a `node_modules/`, and an
    /// untracked notes file and folder that are not build output.
    fn cook(&self, issue: u64, target_bytes: usize) -> TaskMeta {
        let wt = self.home.root().join(format!("worktrees/app/i{issue}"));
        let branch = format!("cook-{issue}");
        git(
            &self.root,
            &[
                "worktree",
                "add",
                "-qb",
                &branch,
                wt.to_str().unwrap_or_default(),
            ],
        );
        write(&wt.join("target/debug/app"), target_bytes);
        write(&wt.join("node_modules/left-pad/index.js"), 4096);
        write(&wt.join("notes.txt"), 10);
        write(&wt.join("scratch/draft.md"), 10);
        let mut extra = BTreeMap::new();
        extra.insert("protected_at".into(), "2026-12-18T00:00:00Z".into());
        let m = TaskMeta {
            id: TaskId::new(&format!("app-i{issue}")).unwrap_or_else(|e| unreachable!("{e}")),
            role: Role::Cook,
            repo: "acme/app".into(),
            root: self.root.clone(),
            worktree: Some(wt),
            agent: kitchn_core::Agent::Claude,
            window: None,
            block: None,
            issue: Some(issue),
            pr: None,
            branch: Some(branch),
            subject: None,
            created_at: Some("2026-12-01T00:00:00Z".into()),
            released_at: None,
            done: None,
            extra,
        };
        self.home.save(&m).unwrap_or_else(|e| unreachable!("{e}"));
        m
    }

    fn sous(&self) {
        crate::sous::Sous::new(&self.home, "app")
            .save(&crate::sous::SousMeta {
                name: "app".into(),
                root: self.root.clone(),
                ..crate::sous::SousMeta::default()
            })
            .unwrap_or_else(|e| unreachable!("{e}"));
    }

    fn tend(&self, fake: &Fake, after: u64) -> Vec<Trimmed> {
        tend_in(&self.home, fake, &self.cargo, self.made + after)
            .unwrap_or_else(|e| unreachable!("{e:#}"))
    }

    fn cleaned(&self) -> String {
        fs::read_to_string(&self.log).unwrap_or_default()
    }
}

fn wt(m: &TaskMeta) -> PathBuf {
    m.worktree.clone().unwrap_or_default()
}

/// Plenty of space: 400 GB free of 500.
const ROOMY: Disk = Disk {
    free: 400 * GB,
    total: 500 * GB,
};

#[test]
fn an_idle_protected_worktrees_build_output_goes_through_cargo_clean_and_its_source_stays() {
    let h = House::new();
    let cook = h.cook(89, 50_000);
    let fake = Fake {
        disk: Some(ROOMY),
        ..Fake::default()
    };
    let trimmed = h.tend(&fake, 3 * H);
    let wt = wt(&cook);
    assert_eq!(
        h.cleaned(),
        format!(
            "{} clean --target-dir {}\n",
            wt.display(),
            wt.join("target").display()
        )
    );
    assert!(!wt.join("target").exists() && !wt.join("node_modules").exists());
    for kept in [
        "Cargo.toml",
        "src/main.rs",
        "package-lock.json",
        "notes.txt",
        "scratch/draft.md",
    ] {
        assert!(wt.join(kept).is_file(), "{kept} was removed");
    }
    let [done] = trimmed.as_slice() else {
        unreachable!("one trim expected: {trimmed:?}")
    };
    assert_eq!((done.project.as_str(), done.label.as_str()), ("app", "#89"));
    assert!(done.bytes >= 50_000, "{done:?}");
    assert_eq!(done.idle / H, 3);
    // Still protected: protection keeps the code, not the build output.
    let now = h
        .home
        .load(&cook.id)
        .unwrap_or_else(|e| unreachable!("{e}"));
    assert!(now.extra_str("protected_at").is_some());
    let feed = kitchn_core::recent_activity(&h.home, &cook.id, 5);
    assert!(
        feed.iter()
            .any(|a| a.text.starts_with("trimmed ") && a.text.ends_with("(idle 3 h)")),
        "{feed:?}"
    );
    let events = crate::watch::recent_events(&h.home, 5).join("\n");
    assert!(
        events.contains("app: trimmed ") && events.contains("from #89 (idle 3 h)"),
        "{events}"
    );
    // Nothing left: the next pass runs no command.
    assert_eq!(h.tend(&fake, 4 * H), [] as [crate::disk::Trimmed; 0]);
    assert_eq!(h.cleaned().lines().count(), 1);
}

#[test]
fn a_running_agent_or_work_attributed_to_the_task_keeps_its_output() {
    let h = House::new();
    let cook = h.cook(89, 1000);
    let mut fake = Fake {
        disk: Some(ROOMY),
        ..Fake::default()
    };
    for state in [
        TaskState::Working,
        TaskState::Starting,
        TaskState::Blocked("owner".into()),
    ] {
        fake.states.insert(cook.id.to_string(), state);
        assert_eq!(h.tend(&fake, 3 * H), [] as [crate::disk::Trimmed; 0]);
    }
    fake.states.clear();
    fake.held
        .insert(wt(&cook), Ok("cargo runs in it (pid 42)".into()));
    assert_eq!(h.tend(&fake, 3 * H), [] as [crate::disk::Trimmed; 0]);
    let shown = show(&h.home, &fake, &h.cargo, h.made + 3 * H).unwrap_or_default();
    assert!(
        shown.contains("app #89: ") && shown.contains("kept: cargo runs in it (pid 42)"),
        "{shown}"
    );
    // Processes that cannot be read keep it too.
    fake.held
        .insert(wt(&cook), Err("lsof could not read every process".into()));
    assert_eq!(h.tend(&fake, 3 * H), [] as [crate::disk::Trimmed; 0]);
    assert_eq!(h.cleaned(), "");
    assert!(wt(&cook).join("target/debug/app").is_file());
}

#[test]
fn a_recent_change_keeps_it_until_idle_long_enough() {
    let h = House::new();
    let cook = h.cook(89, 1000);
    let fake = Fake {
        disk: Some(ROOMY),
        ..Fake::default()
    };
    assert_eq!(h.tend(&fake, 30 * 60), [] as [crate::disk::Trimmed; 0]);
    let shown = show(&h.home, &fake, &h.cargo, h.made + 30 * 60).unwrap_or_default();
    assert!(
        shown.contains("trimmed in 1 h (changed 30 min ago)"),
        "{shown}"
    );
    assert!(shown.contains("next pass in 5 min"), "{shown}");
    assert_eq!(h.cleaned(), "");
    // Build output changing is not work: only source counts.
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(10 * H);
    fs::File::options()
        .write(true)
        .open(wt(&cook).join("target/debug/app"))
        .and_then(|f| f.set_modified(later))
        .unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(h.tend(&fake, 3 * H).len(), 1);
}

#[test]
fn low_space_trims_after_fifteen_minutes_largest_first() {
    let cfg = Config::default();
    assert_eq!(Pressure::Normal.idle_after(&cfg), Some(2 * H));
    assert_eq!(Pressure::Low.idle_after(&cfg), Some(15 * 60));
    assert_eq!(Pressure::Floor.idle_after(&cfg), Some(15 * 60));
    let mut off = Config::default();
    off.trim_idle_hours = 0;
    assert_eq!(Pressure::Normal.idle_after(&off), None);
    assert_eq!(Pressure::Low.idle_after(&off), Some(15 * 60));
    let disk = |free_gb: u64, total_gb: u64| {
        Some(Disk {
            free: free_gb * GB,
            total: total_gb * GB,
        })
    };
    assert_eq!(Pressure::of(disk(400, 500), &cfg), Pressure::Normal);
    assert_eq!(Pressure::of(disk(50, 500), &cfg), Pressure::Normal);
    assert_eq!(Pressure::of(disk(49, 500), &cfg), Pressure::Low);
    assert_eq!(
        Pressure::of(disk(90, 1000), &cfg),
        Pressure::Low,
        "under a tenth"
    );
    assert_eq!(Pressure::of(disk(9, 500), &cfg), Pressure::Floor);
    assert_eq!(Pressure::of(None, &cfg), Pressure::Normal);

    let h = House::new();
    h.cook(89, 1000);
    h.cook(91, 90_000);
    let mut fake = Fake {
        disk: Some(ROOMY),
        ..Fake::default()
    };
    assert_eq!(h.tend(&fake, 30 * 60), [] as [crate::disk::Trimmed; 0]);
    fake.disk = disk(20, 500);
    let order: Vec<String> = h
        .tend(&fake, 30 * 60)
        .into_iter()
        .map(|t| t.label)
        .collect();
    assert_eq!(order, ["#91", "#89"]);
    assert!(fake.told.borrow().is_empty(), "low is not the floor");
}

#[test]
fn under_the_floor_each_sous_chef_and_the_owner_hear_of_the_biggest_once_in_a_while() {
    let h = House::new();
    let a = h.cook(89, 1000);
    let mut fake = Fake {
        disk: Some(Disk {
            free: 5 * GB,
            total: 500 * GB,
        }),
        ..Fake::default()
    };
    // Working: kept, and named among the biggest.
    fake.states.insert(a.id.to_string(), TaskState::Working);
    assert_eq!(h.tend(&fake, 60), [] as [crate::disk::Trimmed; 0]);
    let told = fake.told.borrow().clone();
    let [(root, text)] = told.as_slice() else {
        unreachable!("one sous-chef told: {told:?}")
    };
    assert_eq!(root, &h.root);
    assert!(
        text.contains("5.0 GB free, under the 10 GB floor") && text.contains("app #89 "),
        "{text}"
    );
    assert_eq!(fake.notified.borrow().len(), 1);
    assert!(
        crate::watch::recent_events(&h.home, 3)
            .join("\n")
            .contains("under the 10 GB floor")
    );
    assert_eq!(h.tend(&fake, 2 * H), [] as [crate::disk::Trimmed; 0]);
    assert_eq!(fake.told.borrow().len(), 1, "not again within six hours");
    assert_eq!(h.tend(&fake, 7 * H), [] as [crate::disk::Trimmed; 0]);
    assert_eq!(fake.told.borrow().len(), 2);
}

#[test]
fn finished_cooks_whose_pr_ended_are_offered_once_per_project() {
    let h = House::new();
    h.sous();
    let merged = h.cook(89, 10);
    let open = h.cook(90, 10);
    let mut pushed = h.cook(91, 10);
    pushed.done = Some(kitchn_core::MarkedDone {
        at: "2026-12-01T00:00:00Z".into(),
        why: "reported".into(),
    });
    h.home.save(&pushed).unwrap_or_else(|e| unreachable!("{e}"));
    // Pushed, but finished just now (its report), or when is unknown.
    let fresh = h.cook(92, 10);
    write(&wt(&fresh).join(kitchn_core::COOK_REPORT), 10);
    let unknown = h.cook(93, 10);
    let mut fake = Fake {
        disk: Some(ROOMY),
        ..Fake::default()
    };
    fake.ended.insert(merged.id.to_string(), Ended::Merged);
    for m in [&pushed, &fresh, &unknown] {
        fake.pushed.push(m.id.to_string());
    }
    // Old enough, pushed: offered; not ended and not pushed: not.
    h.tend(&fake, 60);
    let sous = crate::sous::task_id("app").unwrap_or_else(|e| unreachable!("{e}"));
    let asked = kitchn_core::questions(&h.home, &sous);
    let [q] = asked.as_slice() else {
        unreachable!("one question: {asked:?}")
    };
    assert!(
        q.text
            .starts_with("Release finished cooks in app? #89 (PR merged), #91 (pushed, "),
        "{}",
        q.text
    );
    for not in ["#90", "#92", "#93"] {
        assert!(!q.text.contains(not), "{}", q.text);
    }
    assert_eq!(q.options, [RELEASE_ALL, KEEP, PICK]);
    assert_eq!(open_release(&h.home, "app"), Some(q.n));
    // An hour on, the same cooks are not asked about again.
    h.tend(&fake, 2 * H);
    assert_eq!(kitchn_core::questions(&h.home, &sous).len(), 1);
    // The owner picks one: only it is unprotected and handed to dishwash.
    let mut washed = Vec::new();
    // Dishwash that cannot start leaves the answer open, to be given again,
    // and the cook protected as it was.
    let failed = answer_release_with(&h.home, "app", q.n, "pick #89", "owner", |_| {
        bail!("no kitchn to start")
    })
    .map_or_else(|e| format!("{e:#}"), |()| String::new());
    assert!(
        failed.starts_with(&format!("Q{} is not applied yet", q.n)),
        "{failed}"
    );
    assert_eq!(open_release(&h.home, "app"), Some(q.n));
    assert!(
        h.home
            .load(&merged.id)
            .unwrap_or_else(|e| unreachable!("{e}"))
            .extra_str("protected_at")
            .is_some()
    );
    let chosen = |m: &TaskMeta| {
        h.home
            .load(&m.id)
            .unwrap_or_else(|e| unreachable!("{e}"))
            .extra
            .contains_key(crate::release_kept::CHOSEN)
    };
    assert!(!chosen(&merged), "nothing was handed to dishwash");
    answer_release_with(&h.home, "app", q.n, "pick #89", "owner", |ids| {
        washed.extend_from_slice(ids);
        Ok(())
    })
    .unwrap_or_else(|e| unreachable!("{e:#}"));
    assert_eq!(washed, [merged.id.to_string()]);
    let load = |m: &TaskMeta| h.home.load(&m.id).unwrap_or_else(|e| unreachable!("{e}"));
    assert!(load(&merged).extra_str("protected_at").is_none());
    assert!(load(&pushed).extra_str("protected_at").is_some());
    assert!(chosen(&merged) && !chosen(&pushed));
    assert_eq!(open_release(&h.home, "app"), None);
    // Answered once: a second answer is refused.
    assert!(answer_release_with(&h.home, "app", q.n, "release all", "owner", |_| Ok(())).is_err());
    // A cook whose PR ends later gets a question of its own.
    fake.ended.insert(open.id.to_string(), Ended::Closed);
    h.tend(&fake, 3 * H);
    let asked = kitchn_core::questions(&h.home, &sous);
    let last = asked.last().map_or_default(|q| q.text.clone());
    assert_eq!(asked.len(), 2);
    assert!(
        last.contains("#90 (PR closed)") && !last.contains("#89") && !last.contains("#91"),
        "{last}"
    );
}

#[test]
fn a_release_answer_is_one_of_three_and_names_only_listed_cooks() {
    assert_eq!("Release all".parse::<Choice>().ok(), Some(Choice::All));
    assert_eq!(" keep ".parse::<Choice>().ok(), Some(Choice::Keep));
    assert_eq!(
        "pick #89, 91".parse::<Choice>().ok(),
        Some(Choice::Pick(vec!["#89".into(), "91".into()]))
    );
    assert!("pick".parse::<Choice>().is_err());
    assert!("maybe".parse::<Choice>().is_err());

    let h = House::new();
    h.sous();
    let a = h.cook(89, 10);
    let fake = Fake {
        disk: Some(ROOMY),
        ended: BTreeMap::from([(a.id.to_string(), Ended::Merged)]),
        ..Fake::default()
    };
    h.tend(&fake, 60);
    let n = open_release(&h.home, "app").unwrap_or_else(|| unreachable!("asked"));
    let err = answer_release_with(&h.home, "app", n, "pick #12", "owner", |_| {
        unreachable!("nothing to wash")
    })
    .map_or_else(|e| e.to_string(), |()| String::new());
    assert_eq!(err, format!("Q{n} does not list #12"));
    assert_eq!(open_release(&h.home, "app"), Some(n), "still open");
    answer_release_with(&h.home, "app", n, "keep", "owner", |_| unreachable!("kept"))
        .unwrap_or_else(|e| unreachable!("{e:#}"));
    let now = h.home.load(&a.id).unwrap_or_else(|e| unreachable!("{e}"));
    assert!(now.extra_str("protected_at").is_some());
}

#[test]
fn only_kitchns_own_worktrees_are_trimmed() {
    let h = House::new();
    let mut cook = h.cook(89, 1000);
    // A task whose worktree is the owner's own checkout.
    write(&h.root.join("target/debug/app"), 1000);
    cook.worktree = Some(h.root.clone());
    h.home.save(&cook).unwrap_or_else(|e| unreachable!("{e}"));
    let fake = Fake {
        disk: Some(Disk {
            free: GB,
            total: 500 * GB,
        }),
        ..Fake::default()
    };
    assert_eq!(h.tend(&fake, 3 * H), [] as [crate::disk::Trimmed; 0]);
    assert!(h.root.join("target/debug/app").is_file());
}

#[test]
fn disk_reads_df_and_flags_under_a_tenth_free() {
    let df = "Filesystem 1024-blocks Used Available Capacity Mounted on\n\
              /dev/disk3s5 482797652 300000000 177734375 63% /System/Volumes/Data\n";
    let d = Disk::parse(df).unwrap_or_else(|| unreachable!());
    assert_eq!(d.free, 177_734_375 * 1024);
    assert_eq!(d.free_text(), "182 GB free");
    assert!(!d.low());
    assert!(
        Disk {
            free: 9,
            total: 100
        }
        .low()
    );
    assert!(
        !Disk {
            free: 10,
            total: 100
        }
        .low()
    );
    assert_eq!(Disk::parse(""), None);
    assert_eq!(Disk::parse("header\n/dev/x a b c\n"), None);
}

#[test]
fn sizes_are_decimal_with_a_tenth_below_ten_gigabytes() {
    assert_eq!(size(182_000_000_000), "182 GB");
    assert_eq!(size(9_450_000_000), "9.4 GB");
    assert_eq!(size(1_000_000_000), "1.0 GB");
    assert_eq!(size(850_000_000), "850 MB");
    assert_eq!(size(0), "0 MB");
    assert_eq!(
        (span(59), span(30 * 60), span(3 * H), span(50 * H)),
        ("0 min".into(), "30 min".into(), "3 h".into(), "2 d".into())
    );
}

#[test]
fn a_plan_that_changed_before_the_trim_keeps_the_output_and_says_why() {
    let h = House::new();
    let cook = h.cook(89, 1000);
    let wt = wt(&cook);
    let staged = wt.clone();
    let fake = Fake {
        disk: Some(ROOMY),
        ..Fake::default()
    };
    // Between the judgment and the trim, a file in node_modules/ is staged.
    *fake.at_recheck.borrow_mut() = Some(Box::new(move || {
        write(&staged.join("node_modules/left-pad/patch.js"), 10);
        git(&staged, &["add", "node_modules/left-pad/patch.js"]);
    }));
    assert_eq!(h.tend(&fake, 3 * H), [] as [crate::disk::Trimmed; 0]);
    assert_eq!(*fake.held_calls.borrow(), 2, "judged again under the lock");
    assert_eq!(h.cleaned(), "");
    assert!(wt.join("node_modules/left-pad/patch.js").is_file());
    assert!(wt.join("target/debug/app").is_file());
    let feed = kitchn_core::recent_activity(&h.home, &cook.id, 5);
    assert!(
        feed.iter()
            .any(|a| a.text
                == "build output not trimmed: its build output changed since it was judged"),
        "{feed:?}"
    );
    let events = crate::watch::recent_events(&h.home, 5).join("\n");
    assert!(
        events.contains("app: kept #89's build output: "),
        "{events}"
    );
    // Judged afresh, the tracked folder is no build output: target/ goes,
    // node_modules/ stays.
    assert_eq!(h.tend(&fake, 4 * H).len(), 1);
    assert!(!wt.join("target").exists());
    assert!(wt.join("node_modules/left-pad/patch.js").is_file());
}

#[test]
fn the_projects_warm_build_is_never_trimmed() {
    let h = House::new();
    let warm = h.cook(89, 1000);
    let other = h.cook(90, 1000);
    fs::write(
        h.home.root().join("config.json"),
        serde_json::json!({
            "owner": "Dana",
            "projects": {"app": {"warmTarget": wt(&warm)}}
        })
        .to_string(),
    )
    .unwrap_or_else(|e| unreachable!("{e}"));
    let fake = Fake {
        disk: Some(Disk {
            free: GB,
            total: 500 * GB,
        }),
        ..Fake::default()
    };
    let shown = show(&h.home, &fake, &h.cargo, h.made + 3 * H).unwrap_or_default();
    assert!(
        shown.contains("app #89: ")
            && shown.contains("kept: the warm build of app (projects.app.warmTarget)"),
        "{shown}"
    );
    let trimmed: Vec<String> = h.tend(&fake, 3 * H).into_iter().map(|t| t.label).collect();
    assert_eq!(trimmed, ["#90"]);
    assert!(wt(&warm).join("target/debug/app").is_file());
    assert!(!wt(&other).join("target").exists());
}

#[cfg(target_os = "macos")]
#[test]
fn a_pass_that_ended_leaves_no_lock_to_a_child_that_shares_its_file() {
    let h = House::new();
    h.cook(89, 1000);
    let child = std::rc::Rc::new(RefCell::new(None));
    let fake = Fake {
        disk: Some(ROOMY),
        at_recheck: RefCell::new(Some(Box::new({
            let (child, lock) = (child.clone(), h.home.root().join("disk.lock"));
            move || *child.borrow_mut() = Some(crate::test_fd::share(&lock))
        }))),
        ..Fake::default()
    };
    assert_eq!(h.tend(&fake, 3 * H).len(), 1);
    assert!(child.borrow().is_some(), "shared while the pass ran");
    h.cook(91, 1000);
    let next: Vec<String> = h.tend(&fake, 3 * H).into_iter().map(|t| t.label).collect();
    assert_eq!(next, ["#91"]);
}

#[test]
fn a_pass_leaves_the_trim_to_the_one_still_running() {
    let h = House::new();
    h.cook(89, 1000);
    let fake = Fake {
        disk: Some(ROOMY),
        ..Fake::default()
    };
    let running =
        fs::File::create(h.home.root().join("disk.lock")).unwrap_or_else(|e| unreachable!("{e}"));
    assert!(running.try_lock().is_ok());
    assert_eq!(h.tend(&fake, 3 * H), [] as [Trimmed; 0]);
    assert_eq!(h.cleaned(), "");
    drop(kitchn_core::FileLock::of(running));
    assert_eq!(h.tend(&fake, 3 * H).len(), 1);
}
