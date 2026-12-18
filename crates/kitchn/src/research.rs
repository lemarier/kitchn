//! `kitchn research`: a read-only commis answers a question about the
//! repository in a detached worktree and writes `research.md`.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use kitchn_core::{
    Agent, Briefs, Card, Home, Pane, Place, Post, Reader, ResearchBrief, RexCli, Role, TaskId,
    TaskMeta, install_standards, output_path, role_card, standards_for,
};

use crate::cook::refuse_open;
use crate::launch::{Headless, model_args, repo_place};
use crate::repo::{Repo, slugify};
use crate::util::{now_utc, say};

/// The options of `kitchn research`.
pub struct ResearchArgs<'a> {
    /// A folder inside the repository.
    pub dir: &'a Path,
    /// Which agent researches (default: the commis station's).
    pub agent: Option<Agent>,
    /// `--model` for the agent (default: the commis station's).
    pub model: Option<String>,
    /// What the checkout is detached at, instead of the default branch.
    pub base: Option<String>,
    /// The question.
    pub question: String,
}

/// The agent and model a worker runs with: the flags, else its station's,
/// else Claude. The station's model goes only with the station's agent: a
/// Claude model means nothing to Codex.
#[must_use]
pub fn choose_worker(
    agent: Option<Agent>,
    model: Option<String>,
    (station_agent, station_model): (Option<Agent>, Option<String>),
) -> (Agent, Option<String>) {
    let chosen = agent.or(station_agent).unwrap_or(Agent::Claude);
    let model =
        model.or_else(|| station_model.filter(|_| station_agent.is_none_or(|s| s == chosen)));
    (chosen, model)
}

/// A read-only checkout of `base` at `wt`, made if missing, and the commit it
/// is at. An existing one is reused only at that commit: a brief must not
/// name a commit its checkout is not at.
pub fn detached_checkout(repo: &Repo, wt: &Path, base: Option<&str>) -> Result<String> {
    if repo.has_origin() {
        repo.git(&["fetch", "-q", "origin"])?;
    }
    let base = base.map_or_else(|| repo.default_base(), str::to_owned);
    let sha = repo
        .git(&["rev-parse", &format!("{base}^{{commit}}")])
        .with_context(|| format!("{base} is not a commit"))?
        .trim()
        .to_owned();
    let path = wt.display().to_string();
    if wt.is_dir() {
        let head = crate::repo::run("git", &["-C", &path, "rev-parse", "HEAD"], None)?;
        if head.trim() != sha {
            bail!(
                "{} is at another commit ({}); dishwash the task that used it, or pass --base {}",
                wt.display(),
                head.trim(),
                head.trim()
            );
        }
        return Ok(sha);
    }
    if let Some(parent) = wt.parent() {
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    repo.git(&["worktree", "add", "-q", "--detach", &path, &sha])?;
    Ok(sha)
}

/// One research run to start.
pub struct Start<'a> {
    /// Its task id.
    pub id: &'a TaskId,
    /// The read-only checkout.
    pub wt: &'a Path,
    /// The commit it is at.
    pub base_sha: &'a str,
    /// The question.
    pub question: &'a str,
    /// Which agent.
    pub agent: Agent,
    /// Its model, if not the agent's default.
    pub model: Option<String>,
    /// The tab or pane label.
    pub title: String,
    /// Where it opens.
    pub place: Place,
}

/// Writes the commis brief and record, and opens the run: its pane and
/// where its note will be.
pub fn start(home: &Home, rex: &RexCli, repo: &Repo, run: Start<'_>) -> Result<(Pane, PathBuf)> {
    let tdir = home.task_dir(run.id);
    fs::create_dir_all(&tdir).with_context(|| format!("creating {}", tdir.display()))?;
    let standards_dir = install_standards(home.root())?;
    let brief = Briefs::new()?.render(
        "research.md",
        &ResearchBrief {
            slug: repo.slug.clone(),
            worktree: run.wt.display().to_string(),
            base_sha: run.base_sha.to_owned(),
            role_card: role_card(Card::Commis),
            standards_dir: standards_dir.display().to_string(),
            standards: standards_for(Reader::Commis, run.wt)
                .into_iter()
                .map(String::from)
                .collect(),
            question: run.question.to_owned(),
        },
    )?;
    fs::write(tdir.join("brief.md"), &brief).context("writing the brief")?;

    let mut extra = BTreeMap::new();
    extra.insert("question".into(), run.question.into());
    extra.insert("base".into(), run.base_sha.into());
    let mut meta = TaskMeta {
        id: run.id.clone(),
        role: Role::Commis,
        repo: repo.slug.clone(),
        root: repo.root.clone(),
        worktree: Some(run.wt.to_path_buf()),
        agent: run.agent,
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
    };
    home.save(&meta)?;
    let out = output_path(home, &meta);
    let pane = Headless {
        title: run.title,
        cwd: run.wt,
        task_id: run.id.as_str(),
        task_dir: &tdir,
        agent: run.agent,
        args: model_args(run.model),
        prompt: brief,
        out: &out,
        place: run.place,
    }
    .open(rex, home)?;
    meta.window = Some(pane.window.clone());
    meta.block = Some(pane.block.clone());
    home.save(&meta)?;
    Ok((pane, out))
}

/// `kitchn research`.
pub fn run(args: ResearchArgs<'_>) -> Result<()> {
    let question = args.question.trim();
    let slug = slugify(question, 40);
    if slug.is_empty() {
        bail!("research needs a question, in a few words");
    }
    let home = Home::from_env()?;
    let rex = RexCli::from_env();
    let repo = Repo::resolve(args.dir)?;
    let (station_agent, station_model) = crate::launch::station(&home, &repo.root, Post::Commis)?;
    let (agent, model) = choose_worker(args.agent, args.model, (station_agent, station_model));
    crate::launch::agent_bin(agent)?;
    let id = TaskId::new(&format!("{}-research-{slug}-{agent}", repo.name))?;
    refuse_open(&home, &rex, &id)?;

    let wt = home
        .root()
        .join("worktrees")
        .join(&repo.name)
        .join(format!("research-{slug}"));
    let base_sha = detached_checkout(&repo, &wt, args.base.as_deref())?;
    let (pane, out) = start(
        &home,
        &rex,
        &repo,
        Start {
            id: &id,
            wt: &wt,
            base_sha: &base_sha,
            question,
            agent,
            model,
            title: format!("research ({agent})"),
            place: repo_place(&rex, &repo.project)?,
        },
    )?;
    println!("{id}\t{}\t{}", pane.block, out.display());
    say(&format!(
        "Research started with {agent}: tab \"research ({agent})\" in {}",
        repo.name
    ));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_station_picks_agent_and_model_without_flags() {
        let station = (Some(Agent::Codex), Some("gpt-x".to_owned()));
        assert_eq!(
            choose_worker(None, None, station),
            (Agent::Codex, Some("gpt-x".to_owned()))
        );
    }

    #[test]
    fn flags_override_the_station() {
        let station = || (Some(Agent::Codex), Some("gpt-x".to_owned()));
        assert_eq!(
            choose_worker(Some(Agent::Claude), Some("opus".into()), station()),
            (Agent::Claude, Some("opus".to_owned()))
        );
        // Another agent than the station's does not get the station's model.
        assert_eq!(
            choose_worker(Some(Agent::Claude), None, station()),
            (Agent::Claude, None)
        );
        // The station's own agent named again keeps its model.
        assert_eq!(
            choose_worker(Some(Agent::Codex), None, station()),
            (Agent::Codex, Some("gpt-x".to_owned()))
        );
        assert_eq!(
            choose_worker(None, Some("sonnet".into()), station()),
            (Agent::Codex, Some("sonnet".to_owned()))
        );
    }

    #[test]
    fn nothing_set_is_claude_with_its_default_model() {
        assert_eq!(
            choose_worker(None, None, (None, None)),
            (Agent::Claude, None)
        );
        // A station with only a model: it applies to whichever agent runs.
        assert_eq!(
            choose_worker(Some(Agent::Codex), None, (None, Some("m".into()))),
            (Agent::Codex, Some("m".to_owned()))
        );
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        crate::repo::run("git", args, Some(dir)).unwrap_or_else(|e| unreachable!("{e}"))
    }

    fn repo_at(root: &Path) -> Repo {
        git(root, &["init", "-q", "-b", "trunk"]);
        git(
            root,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.org",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "one",
            ],
        );
        Repo {
            root: root.to_path_buf(),
            name: "app".into(),
            project: "app".into(),
            slug: "local/app".into(),
            host: crate::code_host::CodeHost::Local { name: "app".into() },
        }
    }

    #[test]
    fn a_detached_checkout_is_made_then_reused_at_the_same_commit() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let root = tmp.path().join("app");
        fs::create_dir_all(&root).unwrap_or_else(|e| unreachable!("{e}"));
        let repo = repo_at(&root);
        let wt = tmp.path().join("wt/research-x");
        let sha = detached_checkout(&repo, &wt, None).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(sha, git(&root, &["rev-parse", "HEAD"]).trim());
        assert_eq!(git(&wt, &["rev-parse", "HEAD"]).trim(), sha);
        assert!(git(&wt, &["branch", "--show-current"]).trim().is_empty());
        let again = detached_checkout(&repo, &wt, Some("trunk"));
        assert_eq!(again.ok(), Some(sha));
    }

    #[test]
    fn a_checkout_at_another_commit_or_a_bad_base_is_refused() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let root = tmp.path().join("app");
        fs::create_dir_all(&root).unwrap_or_else(|e| unreachable!("{e}"));
        let repo = repo_at(&root);
        let wt = tmp.path().join("wt/research-x");
        assert!(detached_checkout(&repo, &wt, Some("no-such-ref")).is_err());
        assert!(!wt.exists());
        detached_checkout(&repo, &wt, None).unwrap_or_else(|e| unreachable!("{e}"));
        git(
            &root,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.org",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "two",
            ],
        );
        let err = detached_checkout(&repo, &wt, None)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(err.contains("at another commit"), "{err}");
    }
}
