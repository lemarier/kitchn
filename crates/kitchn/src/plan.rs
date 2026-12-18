//! `kitchn plan`: research notes first (unless `--research none`), then an
//! interactive gardener that writes the plan folder, has it inspected, asks
//! the owner, and creates issues only after approval. One tab per plan:
//! research panes on the right, the gardener on the left.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::str::FromStr;

use anyhow::{Context, Result, bail};
use kitchn_core::{
    Agent, Briefs, Card, Home, PLAN_DIR, Pane, Place, PlanBrief, Post, Reader, RexCli, Role,
    SplitDirection, TaskId, TaskMeta, install_standards, role_card, standards_for,
};

use crate::cook::refuse_open;
use crate::launch::{Interactive, kitchn_exe, model_args, repo_place};
use crate::repo::{Repo, exclude_add};
use crate::research::{Prepared, Start, choose_worker, detached_checkout, slug_or_time};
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
fn own_dir(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() || !m.is_dir() => {
            bail!(
                "{} is not a plain folder; refusing to write there",
                path.display()
            )
        }
        Ok(_) => Ok(()),
        Err(_) => fs::create_dir(path).with_context(|| format!("creating {}", path.display())),
    }
}

/// Writes `text` to `path`, refusing a link there.
fn write_own(path: &Path, text: &str) -> Result<()> {
    if fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        bail!("{} is a link; refusing to write through it", path.display());
    }
    fs::write(path, text).with_context(|| format!("writing {}", path.display()))
}

/// Writes every research run's brief and record; none opens yet.
fn prepare_research(
    home: &Home,
    rex: &RexCli,
    repo: &Repo,
    (id, slug, wt, base_sha, goal): (&TaskId, &str, &Path, &str, &str),
    agents: &[Agent],
) -> Result<Vec<Prepared>> {
    let station = crate::launch::station(home, &repo.root, Post::Commis)?;
    let ids = agents
        .iter()
        .map(|a| TaskId::new(&format!("{id}-research-{a}")).map_err(anyhow::Error::from))
        .collect::<Result<Vec<_>>>()?;
    for rid in &ids {
        refuse_open(home, rex, rid)?;
    }
    ids.iter()
        .zip(agents)
        .enumerate()
        .map(|(n, (rid, agent))| {
            let (_, model) = choose_worker(Some(*agent), None, station.clone());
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
                        format!("research ({agent})")
                    },
                },
            )
        })
        .collect()
}

/// The gardener, ready to open.
struct Gardener<'a> {
    id: &'a TaskId,
    slug: &'a str,
    wt: &'a Path,
    agent: Agent,
    model: Option<String>,
    brief: String,
}

/// Opens one tab: the first researcher, the gardener on its left (60%),
/// then the other researchers under the first, so research fills the right
/// column. Returns the gardener's pane.
fn open_tab(
    home: &Home,
    rex: &RexCli,
    repo: &Repo,
    research: Vec<Prepared>,
    g: Gardener<'_>,
) -> Result<Pane> {
    let mut research = research.into_iter();
    let first = match research.next() {
        Some(p) => Some(crate::research::open(
            home,
            rex,
            p,
            repo_place(rex, &repo.project)?,
        )?),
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
        None => repo_place(rex, &repo.project)?,
    };
    let pane = Interactive {
        title: format!("plan: {}", g.slug),
        cwd: g.wt,
        task_id: g.id.as_str(),
        agent: g.agent,
        args: model_args(g.model),
        prompt: g.brief,
        place,
    }
    .open(rex, home)?;
    if let Some(a) = &first {
        for p in research {
            crate::research::open(home, rex, p, split(a, SplitDirection::Below, 50))?;
        }
        // Best effort: the gardener's pane takes the keys; the plan runs either way.
        let _ = rex.focus(&pane.block);
    }
    Ok(pane)
}

/// After a failed launch: releases the records whose pane never opened, so
/// a retry is not refused. Panes that did open keep running.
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
    extra.insert("base".into(), base_sha.into());
    extra.insert("research".into(), research.to_vec().into());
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
    let station = crate::launch::station(&home, &repo.root, Post::Gardener)?;
    let (agent, model) = choose_worker(args.agent, args.model, station);
    crate::launch::agent_bin(agent)?;
    for a in args.research.agents() {
        crate::launch::agent_bin(*a)?;
    }
    let slug = plan_slug(goal, &now_utc());
    let id = TaskId::new(&format!("{}-plan-{slug}", repo.name))?;
    refuse_open(&home, &rex, &id)?;
    let tdir = home.task_dir(&id);

    let wt = home
        .root()
        .join("worktrees")
        .join(&repo.name)
        .join(format!("plan-{slug}"));
    let base_sha = detached_checkout(&repo, &wt, args.base.as_deref())?;
    exclude_add(&wt, &format!("/{PLAN_DIR}/"))?;
    let pdir = wt.join(PLAN_DIR);
    own_dir(&pdir)?;
    write_own(&pdir.join("goal.md"), &format!("{goal}\n"))?;
    fs::create_dir_all(&tdir).with_context(|| format!("creating {}", tdir.display()))?;

    let prepared = prepare_research(
        &home,
        &rex,
        &repo,
        (&id, &slug, &wt, &base_sha, goal),
        args.research.agents(),
    )?;
    let research: Vec<String> = prepared.iter().map(|p| p.id().to_string()).collect();
    let brief = render_brief(&home, &repo, (&id, &wt, &pdir, &base_sha), &research, goal)?;
    fs::write(tdir.join("brief.md"), &brief).context("writing the brief")?;
    let mut meta = gardener_meta(&repo, &id, &wt, agent, (goal, &base_sha, &research));
    home.save(&meta)?;

    let mut all: Vec<TaskId> = prepared.iter().map(|p| p.id().clone()).collect();
    all.push(id.clone());
    let gardener = Gardener {
        id: &id,
        slug: &slug,
        wt: &wt,
        agent,
        model,
        brief,
    };
    let pane = match open_tab(&home, &rex, &repo, prepared, gardener) {
        Ok(pane) => pane,
        Err(e) => {
            release_unopened(&home, all);
            return Err(e);
        }
    };
    meta.window = Some(pane.window);
    meta.block = Some(pane.block.clone());
    home.save(&meta)?;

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
