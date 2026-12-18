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
use crate::repo::{Repo, exclude_add, slugify};
use crate::research::{Start, choose_worker, detached_checkout};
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
    let slug = slugify(&words.join(" "), 32);
    if !slug.is_empty() {
        return slug;
    }
    // `2026-12-18T09:41:00Z` → `1218-0941`, as kr named it.
    let digits: String = now.chars().filter(char::is_ascii_digit).collect();
    match (digits.get(4..8), digits.get(8..12)) {
        (Some(day), Some(time)) => format!("{day}-{time}"),
        _ => "plan".to_owned(),
    }
}

/// Starts the research panes; returns the first one's pane (the tab's anchor)
/// and the research task ids.
fn start_research(
    home: &Home,
    rex: &RexCli,
    repo: &Repo,
    (id, slug, wt, base_sha, goal): (&TaskId, &str, &Path, &str, &str),
    agents: &[Agent],
) -> Result<(Option<Pane>, Vec<String>)> {
    let station = crate::launch::station(home, &repo.root, Post::Commis)?;
    let mut anchor: Option<Pane> = None;
    let mut ids = Vec::with_capacity(agents.len());
    for agent in agents {
        let rid = TaskId::new(&format!("{id}-research-{agent}"))?;
        refuse_open(home, rex, &rid)?;
        let (_, model) = choose_worker(Some(*agent), None, station.clone());
        let (title, place) = match &anchor {
            None => (format!("plan: {slug}"), repo_place(rex, &repo.project)?),
            Some(a) => (
                format!("research ({agent})"),
                Place::Split {
                    anchor: a.block.clone(),
                    window: a.window.clone(),
                    direction: SplitDirection::Below,
                    ratio: 50,
                },
            ),
        };
        let (pane, _) = crate::research::start(
            home,
            rex,
            repo,
            Start {
                id: &rid,
                wt,
                base_sha,
                question: goal,
                agent: *agent,
                model,
                title,
                place,
            },
        )?;
        anchor.get_or_insert(pane);
        ids.push(rid.to_string());
    }
    Ok((anchor, ids))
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
    fs::create_dir_all(&pdir).with_context(|| format!("creating {}", pdir.display()))?;
    fs::create_dir_all(&tdir).with_context(|| format!("creating {}", tdir.display()))?;
    fs::write(pdir.join("goal.md"), format!("{goal}\n")).context("writing goal.md")?;

    let (anchor, research) = start_research(
        &home,
        &rex,
        &repo,
        (&id, &slug, &wt, &base_sha, goal),
        args.research.agents(),
    )?;

    let brief = render_brief(&home, &repo, (&id, &wt, &pdir, &base_sha), &research, goal)?;
    fs::write(tdir.join("brief.md"), &brief).context("writing the brief")?;

    let mut meta = gardener_meta(&repo, &id, &wt, agent, (goal, &base_sha, &research));
    home.save(&meta)?;

    let place = anchor.as_ref().map_or_else(
        || repo_place(&rex, &repo.project),
        |a| {
            Ok(Place::Split {
                anchor: a.block.clone(),
                window: a.window.clone(),
                direction: SplitDirection::Left,
                ratio: 60,
            })
        },
    )?;
    let pane = Interactive {
        title: format!("plan: {slug}"),
        cwd: &wt,
        task_id: id.as_str(),
        agent,
        args: model_args(model),
        prompt: brief,
        place,
    }
    .open(&rex, &home)?;
    if anchor.is_some() {
        // Best effort: the gardener's pane takes the keys; the plan runs either way.
        let _ = rex.focus(&pane.block);
    }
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
    fn the_plan_slug_drops_links_and_falls_back_to_the_time() {
        assert_eq!(
            plan_slug("Export to CSV, see https://acme.example/spec/12", "x"),
            "export-to-csv-see"
        );
        assert_eq!(
            plan_slug("https://acme.example/x", "2026-12-18T09:41:00Z"),
            "1218-0941"
        );
        assert_eq!(plan_slug("…", "bad"), "plan");
    }
}
