//! `kitchn plan`: research notes first (unless `--research none`), then an
//! interactive gardener that writes the plan folder, has it inspected, asks
//! the owner, and creates issues only after approval. One tab per plan:
//! research panes on the right, the gardener on the left.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use anyhow::{Context, Result, bail};
use kitchn_core::{
    Agent, BlockId, Briefs, Card, Home, Launch, PLAN_DIR, Pane, Place, PlanBrief, Post, Reader,
    RexCli, Role, SplitDirection, TaskId, TaskMeta, install_standards, role_card, standards_for,
};

use crate::cook::refuse_open;
use crate::launch::{agent_args, agent_bin, kitchn_exe, repo_place, tab_command};
use crate::repo::{Repo, exclude_add};
use crate::research::{Prepared, Start, detached_checkout, slug_or_time};
use crate::util::{now_utc, say};

/// Which agents research the goal before the gardener plans it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResearchSet(Vec<Agent>);

impl ResearchSet {
    /// The agents, in launch order.
    #[must_use]
    pub fn agents(&self) -> &[Agent] {
        &self.0
    }
}

impl FromStr for ResearchSet {
    type Err = anyhow::Error;

    /// `claude,codex`, one agent, or `none`.
    fn from_str(s: &str) -> Result<Self> {
        if s.trim() == "none" {
            return Ok(Self(Vec::new()));
        }
        let mut agents = Vec::new();
        for part in s.split(',').map(str::trim) {
            let agent = Agent::from_str(part)
                .map_err(|_| anyhow::anyhow!("--research takes claude, codex or none: {part:?}"))?;
            if agents.contains(&agent) {
                bail!("--research names {agent} twice");
            }
            agents.push(agent);
        }
        Ok(Self(agents))
    }
}

/// The options of `kitchn plan`.
pub struct PlanArgs<'a> {
    /// A folder inside the repository.
    pub dir: &'a Path,
    /// The gardener's agent (default: the gardener station's).
    pub agent: Option<Agent>,
    /// The gardener's model (default: the gardener station's).
    pub model: Option<String>,
    /// Who researches first.
    pub research: ResearchSet,
    /// What the checkout is detached at, instead of the default branch.
    pub base: Option<String>,
    /// The goal, in the owner's words.
    pub goal: String,
}

/// The plan's name: the goal's first words without links, else the time.
#[must_use]
pub fn plan_slug(goal: &str, now: &str) -> String {
    let words: Vec<&str> = goal
        .split_whitespace()
        .filter(|w| !w.contains("://"))
        .collect();
    slug_or_time(&words.join(" "), 32, now)
}

/// A real folder at `path`, made if missing: never a link that could send
/// the plan's files out of the checkout.
pub fn own_dir(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() || !m.is_dir() => {
            bail!(
                "{} is not a plain folder; refusing to write there",
                path.display()
            )
        }
        Ok(_) => Ok(()),
        Err(_) => kitchn_core::private::create_dir(path)
            .with_context(|| format!("creating {}", path.display())),
    }
}

/// Writes `text` to `path`, refusing a link there.
pub fn write_own(path: &Path, text: &str) -> Result<()> {
    if fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        bail!("{} is a link; refusing to write through it", path.display());
    }
    kitchn_core::private::write(path, text).with_context(|| format!("writing {}", path.display()))
}

/// Writes every research run's brief and record; none opens yet.
fn prepare_research(
    home: &Home,
    repo: &Repo,
    (id, slug, wt, base_sha, goal): (&TaskId, &str, &Path, &str, &str),
    agents: &[Agent],
) -> Result<Vec<Prepared>> {
    let config = crate::launch::project_config(home, &repo.root)?;
    let ids = agents
        .iter()
        .map(|a| TaskId::new(&format!("{id}-research-{a}")).map_err(anyhow::Error::from))
        .collect::<Result<Vec<_>>>()?;
    ids.iter()
        .zip(agents)
        .enumerate()
        .map(|(n, (rid, agent))| {
            let (_, model) = config.worker(Post::Commis, Some(*agent), None, *agent);
            crate::research::prepare(
                home,
                repo,
                Start {
                    id: rid,
                    wt,
                    base_sha,
                    question: goal,
                    agent: *agent,
                    model,
                    // The first pane opens the tab, which it names.
                    title: if n == 0 {
                        format!("plan: {slug}")
                    } else {
                        crate::launch::tab_label("research", goal)
                    },
                },
            )
        })
        .collect()
}

/// The file whose appearance starts the gardener's agent: written only once
/// every pane of the plan is saved, so its first turn (`kitchn wait` on the
/// research) never reads a record without its pane.
const GO_FILE: &str = "gardener.go";

/// How long the gardener's pane waits for [`GO_FILE`], in tenths of a second.
const GATE_TENTHS: u32 = 1200;

/// How long plan waits for the gate to say it waits, in tenths of a second.
const ACK_TENTHS: u32 = 300;

/// Waits for the file `$1` (at most `$2` tenths of a second), then runs the
/// rest. It says it waits with `$1.waiting`; plan starts it by renaming that
/// file to `$1`. Giving up, it renames it to `$1.expired` first, so exactly
/// one of the two renames wins: plan never starts a gate that gave up.
const GATE: &str = r#"go=$1; limit=$2; shift 2; n=0
: > "$go.waiting"
while [ ! -e "$go" ]; do
  n=$((n + 1))
  if [ "$n" -gt "$limit" ]; then
    if mv "$go.waiting" "$go.expired" 2>/dev/null || [ ! -e "$go" ]; then
      echo "kitchn: the plan's panes did not all open; this planner did not start." >&2
      exit 1
    fi
  fi
  sleep 0.1
done
exec "$@""#;

/// `go` with `suffix` appended to its name.
fn beside(go: &Path, suffix: &str) -> PathBuf {
    let mut name = go.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

/// Starts a gardener's gate: claims its `.waiting` file as `go`, once it
/// exists, waiting at most `ack_tenths` tenths of a second for it. Refuses
/// when the gate already gave up, or never said it waits.
fn start_gate(go: &Path, ack_tenths: u32) -> Result<()> {
    let (waiting, expired) = (beside(go, ".waiting"), beside(go, ".expired"));
    for _ in 0..=ack_tenths {
        match fs::rename(&waiting, go) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e).with_context(|| format!("starting {}", waiting.display())),
        }
        if expired.exists() {
            bail!("the planner gave up waiting before the plan's panes were saved");
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    bail!(
        "the planner's pane never said it waits ({})",
        waiting.display()
    )
}

/// `program args…`, run only once `go` exists.
#[must_use]
pub fn gated(go: &Path, limit_tenths: u32, program: &str, args: &[String]) -> Vec<String> {
    let mut all = vec![
        "-c".to_owned(),
        GATE.to_owned(),
        "kitchn-gate".to_owned(),
        go.display().to_string(),
        limit_tenths.to_string(),
        program.to_owned(),
    ];
    all.extend(args.iter().cloned());
    all
}

/// What opening a plan's tab needs from Rex (a fake in tests).
trait TabOps {
    /// Opens a research pane (its record saved with its pane).
    fn open_research(&self, p: Prepared, place: Place) -> Result<Pane>;
    /// Opens the gardener's pane, its agent waiting for the go file.
    fn open_gardener(&self, place: Place) -> Result<Pane>;
    /// The gardener's agent was let start: a run for the ledger.
    fn gardener_started(&self) {}
    /// Closes a pane kitchn opened (best effort).
    fn close(&self, block: &BlockId);
    /// Gives a pane the keys (best effort).
    fn focus(&self, block: &BlockId);
}

/// The gardener, ready to open.
struct Gardener<'a> {
    worker: crate::launch::Worker,
    slug: &'a str,
    wt: &'a Path,
    brief: String,
    go: PathBuf,
}

/// [`TabOps`] in Rex.
struct RexTab<'a> {
    home: &'a Home,
    rex: &'a RexCli,
    gardener: Gardener<'a>,
}

impl TabOps for RexTab<'_> {
    fn open_research(&self, p: Prepared, place: Place) -> Result<Pane> {
        crate::research::open(self.home, self.rex, p, place)
    }

    fn open_gardener(&self, place: Place) -> Result<Pane> {
        let g = &self.gardener;
        let mut args = agent_args(
            g.worker.agent,
            g.worker.subagent_cap(self.home, g.wt),
            g.worker.model_args(),
        );
        args.push("--".into());
        args.push(g.brief.clone());
        let program = agent_bin(g.worker.agent)?;
        let pane = self.rex.open(&Launch {
            title: format!("plan: {}", g.slug),
            cwd: g.wt.to_path_buf(),
            env: g.worker.env(self.home, g.wt)?,
            command: tab_command("/bin/sh", &gated(&g.go, GATE_TENTHS, &program, &args)),
            place,
        })?;
        Ok(pane)
    }

    fn gardener_started(&self) {
        self.gardener.worker.note_started(self.home);
    }

    fn close(&self, block: &BlockId) {
        // Best effort: the gardener's agent never started in it.
        let _ = self.rex.close_block(block);
    }

    fn focus(&self, block: &BlockId) {
        // Best effort: the gardener's pane takes the keys; the plan runs either way.
        let _ = self.rex.focus(block);
    }
}

/// Opens one tab: the first researcher, the gardener on its left (60%),
/// then the other researchers under the first, so research fills the right
/// column. Each pane is saved as soon as it opens; the gardener's agent
/// starts (`go`) only after all of them are. If a later pane fails, the
/// gardener's unstarted pane is closed and its record released.
fn open_tab(
    home: &Home,
    ops: &impl TabOps,
    research: Vec<Prepared>,
    meta: &mut TaskMeta,
    go: &Path,
    place: Place,
) -> Result<Pane> {
    // A previous launch's gate files would start this gardener too early,
    // or read as this one's.
    for file in [
        go.to_path_buf(),
        beside(go, ".waiting"),
        beside(go, ".expired"),
    ] {
        match fs::remove_file(&file) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e).with_context(|| format!("removing {}", file.display())),
        }
    }
    let mut research = research.into_iter();
    let first = match research.next() {
        Some(p) => Some(ops.open_research(p, place.clone())?),
        None => None,
    };
    let split = |a: &Pane, direction, ratio| Place::Split {
        anchor: a.block.clone(),
        window: a.window.clone(),
        direction,
        ratio,
    };
    let place = match &first {
        Some(a) => split(a, SplitDirection::Left, 60),
        None => place,
    };
    let pane = ops.open_gardener(place)?;
    // Only the pane's fields: the record may have changed since it was
    // saved (a release, a protection, `kitchn done`).
    match home.update(&meta.id, |m| {
        m.window = Some(pane.window.clone());
        m.block = Some(pane.block.clone());
    }) {
        Ok((saved, ())) => *meta = saved,
        Err(e) => {
            // Its agent has not started (no go file): close it rather than
            // leave a pane no record names.
            ops.close(&pane.block);
            return Err(e.into());
        }
    }
    let rest = first.as_ref().map_or(Ok(()), |a| {
        research.try_for_each(|p| {
            ops.open_research(p, split(a, SplitDirection::Below, 50))
                .map(drop)
        })
    });
    let started = rest.and_then(|()| start_gate(go, ACK_TENTHS));
    if let Err(e) = started {
        ops.close(&pane.block);
        crate::research::release_unlaunched(home, meta);
        return Err(e);
    }
    ops.gardener_started();
    if first.is_some() {
        ops.focus(&pane.block);
    }
    Ok(pane)
}

/// What a previous plan under the same id left: its collected plan,
/// creation record and approval request in the task folder, and its plan
/// folder in the worktree.
const PREVIOUS: [(&str, Previous); 4] = [
    ("plan", Previous::Task),
    ("issues-created.json", Previous::Task),
    (crate::approval::REQUEST, Previous::Task),
    ("", Previous::PlanDir),
];

/// Where a previous plan's file lives.
#[derive(Debug, Clone, Copy)]
enum Previous {
    /// In the task folder.
    Task,
    /// The worktree's plan folder's contents.
    PlanDir,
}

/// Moves what a previous plan under this id left into
/// `<task>/archive/<time>/`, so a fresh plan starts with no issue list or
/// outcome of the old one. Returns the archive, if anything was moved.
///
/// # Errors
/// When a file cannot be moved.
pub fn archive_previous(tdir: &Path, pdir: &Path, now: &str) -> Result<Option<PathBuf>> {
    let stamp: String = now.chars().filter(char::is_ascii_alphanumeric).collect();
    let to = tdir.join("archive").join(stamp);
    let mut moved = false;
    for (name, place) in PREVIOUS {
        let entries: Vec<(PathBuf, PathBuf)> = match place {
            Previous::Task => {
                let from = tdir.join(name);
                if fs::symlink_metadata(&from).is_err() {
                    continue;
                }
                vec![(from, to.join(name))]
            }
            Previous::PlanDir => fs::read_dir(pdir)
                .map(|rd| {
                    rd.filter_map(std::result::Result::ok)
                        .map(|e| (e.path(), to.join("worktree-plan").join(e.file_name())))
                        .collect()
                })
                .unwrap_or_default(),
        };
        for (from, dest) in entries {
            if let Some(parent) = dest.parent() {
                kitchn_core::private::create_dir_all(parent)
                    .with_context(|| format!("creating {}", parent.display()))?;
            }
            fs::rename(&from, &dest)
                .with_context(|| format!("archiving {} to {}", from.display(), dest.display()))?;
            moved = true;
        }
    }
    Ok(moved.then_some(to))
}

/// After a failed launch: releases the records this launch saved whose pane
/// never opened, so a retry is not refused. A pane that opened is never
/// released, including one whose record could not be saved.
fn release_after_failure(home: &Home, ids: Vec<TaskId>, e: &anyhow::Error) {
    let running = crate::research::opened_unsaved(e).map(|o| o.id.clone());
    let maybe = crate::launch::may_be_running(e).map(|m| m.id.clone());
    release_unopened(
        home,
        ids.into_iter()
            .filter(|id| Some(id) != running.as_ref() && Some(id) != maybe.as_ref()),
    );
}

/// Refuses a base that tracks files in the plan folder: they are the
/// repository's, not a previous plan's, and must not be moved or mixed in.
fn refuse_tracked_plan(wt: &Path) -> Result<()> {
    let tracked = crate::repo::run(
        "git",
        &["-C", &wt.display().to_string(), "ls-files", "--", PLAN_DIR],
        None,
    )?;
    if let Some(first) = tracked.lines().next() {
        bail!("the base tracks {first}: kitchn's plan folder {PLAN_DIR} would collide with it");
    }
    Ok(())
}

/// Releases the records whose pane never opened (see [`release_after_failure`]).
fn release_unopened(home: &Home, ids: impl IntoIterator<Item = TaskId>) {
    for id in ids {
        if let Ok(mut m) = home.load(&id)
            && m.block.is_none()
            && m.is_open()
        {
            crate::research::release_unlaunched(home, &mut m);
        }
    }
}

/// The gardener's brief, from the template.
fn render_brief(
    home: &Home,
    repo: &Repo,
    (id, wt, pdir, base_sha): (&TaskId, &Path, &Path, &str),
    research: &[String],
    goal: &str,
) -> Result<String> {
    let standards_dir = install_standards(home.root())?;
    let memory =
        crate::memory::for_project_brief(home, &repo.project, kitchn_core::MemoryFile::Gardener);
    Ok(Briefs::new()?.render(
        "plan.md",
        &PlanBrief {
            slug: repo.slug.clone(),
            worktree: wt.display().to_string(),
            base_sha: base_sha.to_owned(),
            plan_dir: pdir.display().to_string(),
            task_id: id.to_string(),
            kitchn: kitchn_exe(),
            role_card: role_card(Card::Gardener),
            standards_dir: standards_dir.display().to_string(),
            standards: standards_for(Reader::Gardener, wt)
                .into_iter()
                .map(String::from)
                .collect(),
            host: repo.host.kind().to_owned(),
            research: research.to_vec(),
            goal: goal.to_owned(),
        },
        &memory,
    )?)
}

/// One line per research task: id, pane, where its note goes.
fn print_research(home: &Home, research: &[String]) -> Result<()> {
    for rid in research {
        let r = home.load(&TaskId::new(rid)?)?;
        println!(
            "{rid}\t{}\t{}",
            r.block
                .as_ref()
                .map(ToString::to_string)
                .unwrap_or_default(),
            kitchn_core::output_path(home, &r).display()
        );
    }
    Ok(())
}

/// The gardener's task record, before its pane opens.
fn gardener_meta(
    repo: &Repo,
    id: &TaskId,
    wt: &Path,
    agent: Agent,
    (goal, base_sha, research): (&str, &str, &[String]),
) -> TaskMeta {
    let mut extra = BTreeMap::new();
    extra.insert("goal".into(), goal.into());
    extra.extend(crate::account::for_record(&repo.slug));
    extra.insert("base".into(), base_sha.into());
    extra.insert("research".into(), research.to_vec().into());
    extra.insert(
        crate::approval::RUN.into(),
        crate::approval::new_run().into(),
    );
    TaskMeta {
        id: id.clone(),
        role: Role::Gardener,
        repo: repo.slug.clone(),
        root: repo.root.clone(),
        worktree: Some(wt.to_path_buf()),
        agent,
        window: None,
        block: None,
        issue: None,
        pr: None,
        branch: None,
        subject: None,
        created_at: Some(now_utc()),
        released_at: None,
        done: None,
        extra,
    }
}

/// `kitchn plan`.
pub fn run(args: PlanArgs<'_>) -> Result<()> {
    let goal = args.goal.trim();
    if goal.is_empty() {
        bail!("plan needs a goal");
    }
    let home = Home::from_env()?;
    let rex = RexCli::from_env();
    let repo = Repo::resolve(args.dir)?;
    crate::launch::check_new(&home, &repo.project, &repo.slug)?;
    let config = crate::launch::project_config(&home, &repo.root)?;
    let (agent, model) = config.worker(Post::Gardener, args.agent, args.model, Agent::Claude);
    crate::launch::agent_bin(agent)?;
    for a in args.research.agents() {
        crate::launch::agent_bin(*a)?;
    }
    let slug = plan_slug(goal, &now_utc());
    let id = TaskId::fresh(&format!("{}-plan-{slug}", repo.name))?;
    refuse_open(&home, &rex, &id)?;
    let tdir = home.task_dir(&id);

    let wt = home
        .root()
        .join("worktrees")
        .join(&repo.name)
        .join(format!("plan-{slug}"));
    let research_ids = args
        .research
        .agents()
        .iter()
        .map(|a| TaskId::new(&format!("{id}-research-{a}")).map_err(anyhow::Error::from))
        .collect::<Result<Vec<_>>>()?;
    for rid in &research_ids {
        refuse_open(&home, &rex, rid)?;
    }
    let base_sha = detached_checkout(&repo, &wt, args.base.as_deref())?;
    refuse_tracked_plan(&wt)?;
    exclude_add(&wt, &format!("/{PLAN_DIR}/"))?;
    let pdir = wt.join(PLAN_DIR);
    own_dir(&pdir)?;
    kitchn_core::private::create_dir_all(&tdir)
        .with_context(|| format!("creating {}", tdir.display()))?;
    // The previous run's waiting approval can no longer be answered.
    crate::approval::withdraw(&home, &id, &format!("{id} was planned again"))?;
    if let Some(to) = archive_previous(&tdir, &pdir, &now_utc())? {
        eprintln!("kitchn: the previous plan's files are in {}", to.display());
    }
    write_own(&pdir.join("goal.md"), &format!("{goal}\n"))?;

    let research: Vec<String> = research_ids.iter().map(ToString::to_string).collect();
    let mut all = research_ids;
    all.push(id.clone());
    // Placed before any record is saved, so a refusal here leaves none.
    let first = repo_place(&rex, &repo.project)?;
    // From the first record saved on, any failure releases what this launch
    // saved and never opened.
    let launched = (|| -> Result<Pane> {
        let prepared = prepare_research(
            &home,
            &repo,
            (&id, &slug, &wt, &base_sha, goal),
            args.research.agents(),
        )?;
        let brief = render_brief(&home, &repo, (&id, &wt, &pdir, &base_sha), &research, goal)?;
        kitchn_core::private::write(tdir.join("brief.md"), &brief).context("writing the brief")?;
        let mut meta = gardener_meta(&repo, &id, &wt, agent, (goal, &base_sha, &research));
        crate::launch::save_new_in_worktree(&home, &meta)?;
        let go = tdir.join(GO_FILE);
        let worker = crate::launch::Worker::new(&id, kitchn_core::RunRole::Gardener, agent, model);
        let ops = RexTab {
            home: &home,
            rex: &rex,
            gardener: Gardener {
                worker,
                slug: &slug,
                wt: &wt,
                brief,
                go: go.clone(),
            },
        };
        open_tab(&home, &ops, prepared, &mut meta, &go, first)
    })();
    let pane = match launched {
        Ok(pane) => pane,
        Err(e) => {
            release_after_failure(&home, all, &e);
            return Err(e);
        }
    };

    println!("{id}\t{}\t{}", pane.block, pdir.display());
    print_research(&home, &research)?;
    let who: Vec<String> = args
        .research
        .agents()
        .iter()
        .map(ToString::to_string)
        .collect();
    say(&format!(
        "Plan started in tab \"plan: {slug}\" ({}){}",
        repo.name,
        if who.is_empty() {
            String::new()
        } else {
            format!(": {} research first", who.join(" and "))
        }
    ));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn research_sets_parse() {
        let both = ResearchSet::from_str("claude,codex").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(both.agents(), [Agent::Claude, Agent::Codex]);
        let one = ResearchSet::from_str(" codex ").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(one.agents(), [Agent::Codex]);
        let none = ResearchSet::from_str("none").unwrap_or_else(|e| unreachable!("{e}"));
        assert!(none.agents().is_empty());
    }

    #[test]
    fn bad_research_sets_are_refused() {
        for bad in ["", "gemini", "claude,claude", "claude,", "none,codex"] {
            assert!(ResearchSet::from_str(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn plan_files_are_never_written_through_a_link() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let outside = tmp.path().join("outside");
        fs::create_dir_all(&outside).unwrap_or_else(|e| unreachable!("{e}"));
        let plan = tmp.path().join("plan");
        own_dir(&plan).unwrap_or_else(|e| unreachable!("{e}"));
        own_dir(&plan).unwrap_or_else(|e| unreachable!("{e}"));
        write_own(&plan.join("goal.md"), "g").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            fs::read_to_string(plan.join("goal.md")).ok().as_deref(),
            Some("g")
        );

        let linked = tmp.path().join("linked");
        std::os::unix::fs::symlink(&outside, &linked).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(own_dir(&linked).is_err());
        let file_link = plan.join("goal2.md");
        std::os::unix::fs::symlink(outside.join("victim"), &file_link)
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(write_own(&file_link, "x").is_err());
        assert!(!outside.join("victim").exists());
        fs::write(tmp.path().join("file"), "").unwrap_or_else(|e| unreachable!("{e}"));
        assert!(own_dir(&tmp.path().join("file")).is_err());
    }

    #[test]
    fn a_failed_launch_releases_only_records_without_a_pane() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let repo = Repo {
            root: tmp.path().join("app"),
            name: "app".into(),
            project: "app".into(),
            slug: "local/app".into(),
            host: crate::code_host::CodeHost::Local { name: "app".into() },
        };
        let id = |s: &str| TaskId::new(s).unwrap_or_else(|e| unreachable!("{e}"));
        let unopened = gardener_meta(
            &repo,
            &id("app-plan-x"),
            tmp.path(),
            Agent::Claude,
            ("g", "abc", &[]),
        );
        let mut opened = gardener_meta(
            &repo,
            &id("app-plan-y"),
            tmp.path(),
            Agent::Claude,
            ("g", "abc", &[]),
        );
        opened.block = Some(
            kitchn_core::BlockId::new("block:01a2894e-22e7-78d1-beec-6a7dce65db6b")
                .unwrap_or_else(|e| unreachable!("{e}")),
        );
        for m in [&unopened, &opened] {
            home.save(m).unwrap_or_else(|e| unreachable!("{e}"));
        }
        release_unopened(
            &home,
            [id("app-plan-x"), id("app-plan-y"), id("app-plan-none")],
        );
        let load = |s: &str| home.load(&id(s)).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(!load("app-plan-x").is_open());
        assert_eq!(
            load("app-plan-x").extra.get("launch_failed"),
            Some(&serde_json::Value::Bool(true))
        );
        assert!(load("app-plan-y").is_open());
    }

    #[test]
    fn the_gate_runs_the_program_only_once_the_go_file_exists() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let go = tmp.path().join("gardener.go");
        let run = |limit: u32| {
            std::process::Command::new("/bin/sh")
                .args(gated(
                    &go,
                    limit,
                    "/bin/echo",
                    &["started".into(), "--".into()],
                ))
                .output()
                .unwrap_or_else(|e| unreachable!("{e}"))
        };
        // No go file: it gives up after the limit and never runs the program.
        let out = run(2);
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stdout).is_empty());
        assert!(String::from_utf8_lossy(&out.stderr).contains("did not start"));
        // The go file appears while it waits: the program runs with its
        // arguments. Written once the gate says it waits, with 30 s for
        // that on a loaded machine.
        let (late, waiting) = (go.clone(), beside(&go, ".waiting"));
        let writer = std::thread::spawn(move || {
            let began = std::time::Instant::now();
            while !waiting.exists() && began.elapsed() < std::time::Duration::from_secs(30) {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            assert!(waiting.exists(), "the gate never said it waits");
            fs::write(&late, "go").unwrap_or_else(|e| unreachable!("{e}"));
        });
        let out = run(300);
        writer.join().unwrap_or_else(|_| unreachable!());
        assert!(out.status.success());
        assert_eq!(String::from_utf8_lossy(&out.stdout), "started --\n");
    }

    #[test]
    fn plan_starts_a_gate_that_still_waits() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let go = tmp.path().join("gardener.go");
        let gate = {
            let go = go.clone();
            std::thread::spawn(move || {
                std::process::Command::new("/bin/sh")
                    .args(gated(&go, 300, "/bin/echo", &["started".into()]))
                    .output()
                    .unwrap_or_else(|e| unreachable!("{e}"))
            })
        };
        // 30 s each way: neither side's deadline is met by luck.
        start_gate(&go, 300).unwrap_or_else(|e| unreachable!("{e}"));
        let out = gate.join().unwrap_or_else(|_| unreachable!());
        assert!(out.status.success());
        assert_eq!(String::from_utf8_lossy(&out.stdout), "started\n");
    }

    #[test]
    fn plan_never_starts_a_gate_that_gave_up() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let go = tmp.path().join("gardener.go");
        let out = std::process::Command::new("/bin/sh")
            .args(gated(&go, 1, "/bin/echo", &["started".into()]))
            .output()
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(!out.status.success());
        assert!(beside(&go, ".expired").exists());
        let err = start_gate(&go, 2)
            .map_err(|e| e.to_string())
            .err()
            .unwrap_or_default();
        assert!(err.contains("gave up"), "{err}");
        assert!(!go.exists());
    }

    #[test]
    fn plan_gives_up_on_a_gate_that_never_says_it_waits() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let go = tmp.path().join("gardener.go");
        let err = start_gate(&go, 1)
            .map_err(|e| e.to_string())
            .err()
            .unwrap_or_default();
        assert!(err.contains("never said it waits"), "{err}");
        assert!(!go.exists());
    }

    /// Opens nothing: records what it was asked, and fails the research
    /// pane numbered `fail_at` (from 1).
    struct FakeTab<'a> {
        home: &'a Home,
        gardener: TaskId,
        go: PathBuf,
        fail_at: usize,
        /// Makes the gardener's record unwritable once its pane opens.
        lock_gardener: bool,
        /// Protects the gardener's task once its pane opens, as `kitchn protect` may.
        protect_gardener: bool,
        log: std::cell::RefCell<Vec<String>>,
        research_opened: std::cell::Cell<usize>,
    }

    fn pane(n: u8) -> Pane {
        Pane {
            window: "window:01a2894e-22c1-7163-ba6c-6a0c44f06eb8".into(),
            block: BlockId::new(&format!("block:01a2894e-22e7-78d1-beec-6a7dce65db{n:02}"))
                .unwrap_or_else(|e| unreachable!("{e}")),
        }
    }

    impl TabOps for FakeTab<'_> {
        fn open_research(&self, p: Prepared, place: Place) -> Result<Pane> {
            let n = self.research_opened.get() + 1;
            self.research_opened.set(n);
            // When a later research pane opens, the gardener's pane is saved
            // and its agent has not started.
            let saved = self
                .home
                .load(&self.gardener)
                .ok()
                .and_then(|m| m.block)
                .is_some();
            self.log.borrow_mut().push(format!(
                "research {} {:?} gardener-saved={saved} go={}",
                p.id(),
                matches!(
                    place,
                    Place::Split {
                        direction: SplitDirection::Below,
                        ..
                    }
                ),
                self.go.exists()
            ));
            if n == self.fail_at {
                bail!("rex refused the split");
            }
            Ok(pane(n.try_into().unwrap_or(0)))
        }
        fn open_gardener(&self, place: Place) -> Result<Pane> {
            if self.lock_gardener {
                set_mode(&self.home.task_dir(&self.gardener), 0o500);
            }
            if self.protect_gardener {
                let mut m = self
                    .home
                    .load(&self.gardener)
                    .unwrap_or_else(|e| unreachable!("{e}"));
                m.extra
                    .insert("protected_at".into(), "2026-12-18T00:00:00Z".into());
                // And marked done, as `kitchn done` may.
                m.done = Some(kitchn_core::MarkedDone {
                    at: "2026-12-18T00:00:01Z".into(),
                    why: "owner stopped it".into(),
                });
                self.home.save(&m).unwrap_or_else(|e| unreachable!("{e}"));
            }
            self.log.borrow_mut().push(format!(
                "gardener left={} go={}",
                matches!(
                    place,
                    Place::Split {
                        direction: SplitDirection::Left,
                        ratio: 60,
                        ..
                    }
                ),
                self.go.exists()
            ));
            // The gate says it waits, as the real one does once its shell runs.
            fs::write(beside(&self.go, ".waiting"), "").unwrap_or_else(|e| unreachable!("{e}"));
            Ok(pane(99))
        }
        fn close(&self, block: &BlockId) {
            self.log.borrow_mut().push(format!("close {block}"));
        }
        fn focus(&self, block: &BlockId) {
            self.log.borrow_mut().push(format!("focus {block}"));
        }
    }

    fn tab_place() -> Place {
        Place::NewSession { name: "app".into() }
    }

    fn tab_fixture(tmp: &Path) -> (Home, Repo, TaskMeta, Vec<Prepared>) {
        let home = Home::new(tmp.join("home"));
        let repo = Repo {
            root: tmp.join("app"),
            name: "app".into(),
            project: "app".into(),
            slug: "local/app".into(),
            host: crate::code_host::CodeHost::Local { name: "app".into() },
        };
        let id = TaskId::new("app-plan-x").unwrap_or_else(|e| unreachable!("{e}"));
        let meta = gardener_meta(&repo, &id, tmp, Agent::Claude, ("g", "abc", &[]));
        home.save(&meta).unwrap_or_else(|e| unreachable!("{e}"));
        let research = [Agent::Claude, Agent::Codex]
            .iter()
            .map(|a| {
                let rid = TaskId::new(&format!("app-plan-x-research-{a}"))
                    .unwrap_or_else(|e| unreachable!("{e}"));
                crate::research::prepare(
                    &home,
                    &repo,
                    Start {
                        id: &rid,
                        wt: tmp,
                        base_sha: "abc",
                        question: "g",
                        agent: *a,
                        model: None,
                        title: "t".into(),
                    },
                )
                .unwrap_or_else(|e| unreachable!("{e}"))
            })
            .collect();
        (home, repo, meta, research)
    }

    #[test]
    fn the_gardener_starts_only_after_every_pane_is_saved() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, _repo, mut meta, research) = tab_fixture(tmp.path());
        let go = home.task_dir(&meta.id).join(GO_FILE);
        fs::create_dir_all(home.task_dir(&meta.id)).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(&go, "stale").unwrap_or_else(|e| unreachable!("{e}"));
        let ops = FakeTab {
            home: &home,
            gardener: meta.id.clone(),
            go: go.clone(),
            fail_at: 0,
            lock_gardener: false,
            protect_gardener: false,
            log: std::cell::RefCell::default(),
            research_opened: std::cell::Cell::new(0),
        };
        let pane = open_tab(&home, &ops, research, &mut meta, &go, tab_place())
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            ops.log.borrow().clone(),
            [
                "research app-plan-x-research-claude false gardener-saved=false go=false"
                    .to_owned(),
                "gardener left=true go=false".to_owned(),
                "research app-plan-x-research-codex true gardener-saved=true go=false".to_owned(),
                format!("focus {}", pane.block),
            ]
        );
        assert!(go.exists());
        assert!(
            home.load(&meta.id)
                .is_ok_and(|m| m.is_open() && m.block.is_some())
        );
    }

    #[test]
    fn a_protection_or_done_mark_made_while_the_gardener_opens_is_kept() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, _repo, mut meta, research) = tab_fixture(tmp.path());
        let go = home.task_dir(&meta.id).join(GO_FILE);
        let ops = FakeTab {
            home: &home,
            gardener: meta.id.clone(),
            go: go.clone(),
            fail_at: 0,
            lock_gardener: false,
            protect_gardener: true,
            log: std::cell::RefCell::default(),
            research_opened: std::cell::Cell::new(0),
        };
        open_tab(&home, &ops, research, &mut meta, &go, tab_place())
            .unwrap_or_else(|e| unreachable!("{e}"));
        let saved = home.load(&meta.id).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(saved.block.is_some());
        assert!(saved.extra_str("protected_at").is_some());
        assert_eq!(
            saved.done.as_ref().map(|d| d.why.as_str()),
            Some("owner stopped it"),
            "a done mark made meanwhile stays"
        );
    }

    fn set_mode(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
            .unwrap_or_else(|e| unreachable!("{e}"));
    }

    #[test]
    fn a_gardener_whose_record_cannot_be_saved_is_closed_before_it_starts() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, _repo, mut meta, research) = tab_fixture(tmp.path());
        let go = tmp.path().join("gardener.go");
        let ops = FakeTab {
            home: &home,
            gardener: meta.id.clone(),
            go: go.clone(),
            fail_at: 0,
            lock_gardener: true,
            protect_gardener: false,
            log: std::cell::RefCell::default(),
            research_opened: std::cell::Cell::new(0),
        };
        let result = open_tab(&home, &ops, research, &mut meta, &go, tab_place());
        set_mode(&home.task_dir(&meta.id), 0o755);
        assert!(result.is_err());
        let log = ops.log.borrow().clone();
        assert_eq!(log.last(), Some(&format!("close {}", pane(99).block)));
        assert!(
            !log.iter().any(|l| l.contains("research-codex")),
            "nothing opens after the failed save: {log:?}"
        );
        assert!(!go.exists());
    }

    #[test]
    fn cleanup_never_releases_a_pane_that_opened() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, _repo, meta, research) = tab_fixture(tmp.path());
        let ids: Vec<TaskId> = research.iter().map(|p| p.id().clone()).collect();
        let (claude, codex) = (ids[0].clone(), ids[1].clone());
        // The codex pane opened, but its record could not be saved.
        let e = anyhow::Error::new(crate::research::OpenedUnsaved {
            id: codex.clone(),
            block: pane(2).block,
        })
        .context("disk full");
        release_after_failure(
            &home,
            vec![claude.clone(), codex.clone(), meta.id.clone()],
            &e,
        );
        let open = |id: &TaskId| home.load(id).is_ok_and(|m| m.is_open());
        assert!(!open(&claude) && !open(&meta.id));
        assert!(open(&codex));
    }

    #[test]
    fn cleanup_leaves_a_research_pane_rex_did_not_confirm_starting() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, _repo, meta, research) = tab_fixture(tmp.path());
        let ids: Vec<TaskId> = research.iter().map(|p| p.id().clone()).collect();
        let (claude, codex) = (ids[0].clone(), ids[1].clone());
        let unconfirmed = anyhow::Error::from(kitchn_core::Error::RexUnconfirmed {
            command: "split".into(),
            message: "no pane in {}".into(),
            session: "app".into(),
        });
        let e = crate::launch::left_starting(&unconfirmed, &codex);
        release_after_failure(
            &home,
            vec![claude.clone(), codex.clone(), meta.id.clone()],
            &e,
        );
        let open = |id: &TaskId| home.load(id).is_ok_and(|m| m.is_open());
        assert!(!open(&claude) && !open(&meta.id));
        assert!(open(&codex));
        let saved = home.load(&codex).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(!saved.launch_failed());
    }

    #[test]
    fn a_failed_preparation_releases_what_it_saved() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, repo, _meta, _research) = tab_fixture(tmp.path());
        let id = TaskId::new("app-plan-y").unwrap_or_else(|e| unreachable!("{e}"));
        let codex =
            TaskId::new("app-plan-y-research-codex").unwrap_or_else(|e| unreachable!("{e}"));
        let claude =
            TaskId::new("app-plan-y-research-claude").unwrap_or_else(|e| unreachable!("{e}"));
        // The second researcher's folder cannot be written.
        fs::create_dir_all(home.task_dir(&codex)).unwrap_or_else(|e| unreachable!("{e}"));
        set_mode(&home.task_dir(&codex), 0o500);
        let result = prepare_research(
            &home,
            &repo,
            (&id, "y", tmp.path(), "abc", "g"),
            &[Agent::Claude, Agent::Codex],
        );
        set_mode(&home.task_dir(&codex), 0o755);
        let e = result.err().unwrap_or_else(|| unreachable!());
        assert!(
            home.load(&claude).is_ok_and(|m| m.is_open()),
            "saved before the failure"
        );
        release_after_failure(&home, vec![claude.clone(), codex, id], &e);
        assert!(home.load(&claude).is_ok_and(|m| !m.is_open()));
    }

    #[test]
    fn a_base_that_tracks_the_plan_folder_is_refused() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let git = |args: &[&str]| {
            crate::repo::run("git", args, Some(tmp.path())).unwrap_or_else(|e| unreachable!("{e}"))
        };
        git(&["init", "-q", "-b", "main"]);
        assert!(refuse_tracked_plan(tmp.path()).is_ok());
        fs::create_dir_all(tmp.path().join(PLAN_DIR)).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(tmp.path().join(PLAN_DIR).join("plan.md"), "theirs")
            .unwrap_or_else(|e| unreachable!("{e}"));
        // Untracked: a previous plan's, fine.
        assert!(refuse_tracked_plan(tmp.path()).is_ok());
        git(&["add", "-f", ".kr-plan/plan.md"]);
        let err = refuse_tracked_plan(tmp.path())
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(err.contains(".kr-plan/plan.md"), "{err}");
        assert!(refuse_tracked_plan(&tmp.path().join("nowhere")).is_err());
    }

    #[test]
    fn a_failed_last_split_closes_the_unstarted_gardener_and_releases_it() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, _repo, mut meta, research) = tab_fixture(tmp.path());
        let go = home.task_dir(&meta.id).join(GO_FILE);
        let ops = FakeTab {
            home: &home,
            gardener: meta.id.clone(),
            go: go.clone(),
            fail_at: 2,
            lock_gardener: false,
            protect_gardener: false,
            log: std::cell::RefCell::default(),
            research_opened: std::cell::Cell::new(0),
        };
        let err = open_tab(&home, &ops, research, &mut meta, &go, tab_place())
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert_eq!(err, "rex refused the split");
        assert_eq!(
            ops.log.borrow().last().cloned(),
            Some(format!("close {}", pane(99).block))
        );
        assert!(!go.exists(), "the gardener's agent must never start");
        let saved = home.load(&meta.id).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(!saved.is_open());
        assert_eq!(
            saved.extra.get("launch_failed"),
            Some(&serde_json::Value::Bool(true))
        );
    }

    #[test]
    fn a_fresh_plan_archives_what_the_previous_one_left() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (tdir, pdir) = (tmp.path().join("task"), tmp.path().join("wt/.kr-plan"));
        fs::create_dir_all(&tdir).unwrap_or_else(|e| unreachable!("{e}"));
        // Nothing left: nothing moved.
        assert_eq!(
            archive_previous(&tdir, &pdir, "2026-12-18T09:41:00Z").ok(),
            Some(None)
        );
        fs::create_dir_all(tdir.join("plan")).unwrap_or_else(|e| unreachable!("{e}"));
        fs::create_dir_all(&pdir).unwrap_or_else(|e| unreachable!("{e}"));
        for (path, text) in [
            (tdir.join("plan/outcome.md"), "Outcome: approved"),
            (tdir.join("issues-created.json"), "{}"),
            (tdir.join("approval.json"), "{}"),
            (tdir.join("meta.json"), "{}"),
            (pdir.join("issues.json"), "[]"),
            (pdir.join("outcome.md"), "Outcome: approved"),
        ] {
            fs::write(path, text).unwrap_or_else(|e| unreachable!("{e}"));
        }
        let to = archive_previous(&tdir, &pdir, "2026-12-18T09:41:00Z")
            .unwrap_or_else(|e| unreachable!("{e}"))
            .unwrap_or_else(|| unreachable!());
        assert_eq!(to, tdir.join("archive/20261218T094100Z"));
        for kept in [
            "plan/outcome.md",
            "issues-created.json",
            "approval.json",
            "worktree-plan/issues.json",
            "worktree-plan/outcome.md",
        ] {
            assert!(to.join(kept).is_file(), "{kept}");
        }
        assert!(!tdir.join("plan").exists() && !tdir.join("issues-created.json").exists());
        assert!(
            !tdir.join("approval.json").exists(),
            "an unused approval never reaches the next run"
        );
        assert!(pdir.is_dir() && fs::read_dir(&pdir).map_or(9, Iterator::count) == 0);
        assert!(tdir.join("meta.json").is_file(), "the record stays");
    }

    #[test]
    fn the_plan_slug_drops_links_and_falls_back_to_the_time() {
        assert_eq!(
            plan_slug("Export to CSV, see https://acme.example/spec/12", "x"),
            "export-to-csv-see"
        );
        assert_eq!(
            plan_slug("https://acme.example/x", "2026-12-18T09:41:00Z"),
            "1218-0941"
        );
        assert_eq!(plan_slug("…", "bad"), "untitled");
    }
}
