//! `kitchn cook`: a cook for one issue, in its own worktree and Rex tab.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail};
use kitchn_core::{
    Agent, Briefs, COOK_REPORT, Card, Config, CookBrief, Home, Reader, RexCli, Role, StackInfo,
    TaskId, TaskMeta, install_standards, role_card, standards_for, state_of,
};
use serde::Deserialize;

use crate::launch::{Interactive, kitchn_exe, repo_place, spawn_detached};
use crate::repo::{Repo, cook_worktree, exclude_add, run, slugify};
use crate::util::{now_utc, say};

/// The options of `kitchn cook`.
pub struct CookArgs<'a> {
    /// A folder inside the repository.
    pub dir: &'a Path,
    /// The issue number.
    pub issue: u64,
    /// Which agent cooks (default: the cook station's).
    pub agent: Option<Agent>,
    /// `--model` for the agent (default: the cook station's).
    pub model: Option<String>,
    /// What the branch starts from, instead of the default or a stack.
    pub base: Option<String>,
}

#[derive(Debug, Deserialize)]
struct IssueView {
    number: u64,
    title: String,
    body: String,
    state: String,
    url: String,
}

/// Refuses when the task id is open already: one live task per id.
pub fn refuse_open(home: &Home, rex: &RexCli, id: &TaskId) -> Result<()> {
    if let Ok(m) = home.load(id)
        && m.is_open()
    {
        bail!(
            "task {id} is already open ({}); dishwash it first",
            state_of(home, &m, rex)?
        );
    }
    Ok(())
}

/// Warns before a new worktree when the disk is nearly full.
fn disk_check(home: &Home) {
    let free_gb = run("df", &["-k", &home.root().display().to_string()], None)
        .ok()
        .and_then(|t| {
            t.lines()
                .nth(1)?
                .split_whitespace()
                .nth(3)?
                .parse::<u64>()
                .ok()
        })
        .map(|kb| kb / 1_048_576);
    let min = Config::load(home).map_or(30, |c| c.min_free_gb);
    if let Some(gb) = free_gb.filter(|gb| *gb < min) {
        eprintln!(
            "kitchn: only {gb}G free on the disk; each Rust cook can build several GB. Free space with: kitchn clean"
        );
    }
}

/// Picks the base: `--base`, else the one unmerged dependency's branch, else
/// the default branch. Refuses a dependency with no branch yet, or several.
fn choose_base(
    repo: &Repo,
    home: &Home,
    issue: u64,
    body: &str,
    base: Option<String>,
) -> Result<(String, Option<StackInfo>)> {
    if let Some(b) = base {
        return Ok((b, None));
    }
    let mut waiting = Vec::new();
    let mut stacked = Vec::new();
    for d in repo.issue_deps(issue, body) {
        match repo.issue_branch(home, d) {
            Some(b) => stacked.push(StackInfo {
                issue: d,
                branch: b,
            }),
            None => waiting.push(format!("#{d}")),
        }
    }
    if !waiting.is_empty() {
        bail!(
            "#{issue} depends on open {} with no branch yet: cook that first, or pass --base",
            waiting.join(" ")
        );
    }
    match stacked.as_slice() {
        [] => Ok((repo.default_base(), None)),
        [one] => {
            let base = if repo.git_ok(&[
                "show-ref",
                "-q",
                "--verify",
                &format!("refs/heads/{}", one.branch),
            ]) {
                one.branch.clone()
            } else if repo.git_ok(&[
                "show-ref",
                "-q",
                "--verify",
                &format!("refs/remotes/origin/{}", one.branch),
            ]) {
                format!("origin/{}", one.branch)
            } else {
                bail!(
                    "branch {} for #{} not found locally or on origin",
                    one.branch,
                    one.issue
                );
            };
            Ok((base, Some(one.clone())))
        }
        many => {
            let list: Vec<String> = many
                .iter()
                .map(|s| format!("#{}:{}", s.issue, s.branch))
                .collect();
            bail!(
                "#{issue} depends on several unmerged branches ({}): pass --base with the one to build on",
                list.join(" ")
            )
        }
    }
}

/// The cook's brief, from the template.
fn render_brief(
    home: &Home,
    repo: &Repo,
    issue: &IssueView,
    id: &TaskId,
    wt: &Path,
    (branch, base): (&str, &str),
    stack: Option<&StackInfo>,
) -> Result<String> {
    let standards_dir = install_standards(home.root())?;
    let base_sha = run(
        "git",
        &["-C", &wt.display().to_string(), "rev-parse", "HEAD"],
        None,
    )?
    .trim()
    .to_owned();
    Ok(Briefs::new()?.render(
        "cook.md",
        &CookBrief {
            owner: Config::load(home).map(|c| c.owner).unwrap_or_default(),
            process_alert_minutes: Config::load(home).map_or(30, |c| c.process_alert_minutes),
            slug: repo.slug.clone(),
            issue: issue.number,
            worktree: wt.display().to_string(),
            branch: branch.to_owned(),
            base: base.to_owned(),
            base_sha,
            report_name: COOK_REPORT.into(),
            stack: stack.cloned(),
            role_card: role_card(Card::StationCook),
            standards_dir: standards_dir.display().to_string(),
            standards: standards_for(
                Reader::Cook {
                    stacked: stack.is_some(),
                },
                wt,
            )
            .into_iter()
            .map(String::from)
            .collect(),
            kitchn: kitchn_exe(),
            task_id: id.to_string(),
            issue_title: issue.title.clone(),
            issue_url: issue.url.clone(),
            issue_body: issue.body.clone(),
        },
    )?)
}

/// Refuses a branch that exists here or on origin: one writer per branch.
fn ensure_new_branch(repo: &Repo, branch: &str) -> Result<()> {
    if repo.git_ok(&[
        "show-ref",
        "-q",
        "--verify",
        &format!("refs/heads/{branch}"),
    ]) {
        bail!("branch {branch} already exists: one writer per branch");
    }
    if repo.git_ok(&[
        "ls-remote",
        "-q",
        "--exit-code",
        "--heads",
        "origin",
        branch,
    ]) {
        bail!("branch {branch} already exists on origin");
    }
    Ok(())
}

/// The issue, refused unless it is open.
fn fetch_issue(repo: &Repo, number: u64) -> Result<IssueView> {
    let n = number.to_string();
    let json = run(
        "gh",
        &[
            "issue",
            "view",
            &n,
            "-R",
            &repo.slug,
            "--json",
            "number,title,body,state,url",
        ],
        None,
    )?;
    let issue: IssueView = serde_json::from_str(&json).context("reading the issue")?;
    if issue.state != "OPEN" {
        bail!("issue #{number} is not open");
    }
    Ok(issue)
}

/// Refreshes the Cook picker's list, starts the repository's sous-chef if it
/// is not there, and tells the palette.
fn after_start(repo: &Repo, args: &CookArgs<'_>, agent: Agent, stack: Option<&StackInfo>) {
    let root = repo.root.display().to_string();
    spawn_detached(Path::new(&kitchn_exe()), &["next", "-C", &root, "--json"]);
    spawn_detached(Path::new(&kitchn_exe()), &["souschef", "-C", &root]);
    let stacked = stack.map_or_else(String::new, |s| format!(", stacked on #{}", s.issue));
    say(&format!(
        "Cook #{n} started with {agent}{stacked}: tab \"cook #{n}\" in {}",
        repo.name,
        n = args.issue
    ));
}

/// `kitchn cook`.
pub fn run_cook(args: &CookArgs<'_>) -> Result<()> {
    let home = Home::from_env()?;
    let rex = RexCli::from_env();
    let repo = Repo::resolve(args.dir)?;
    let issue = fetch_issue(&repo, args.issue)?;
    let id = TaskId::new(&format!("{}-i{}", repo.name, args.issue))?;
    refuse_open(&home, &rex, &id)?;

    let config = Config::load(&home)?.for_project(&repo.name);
    let (station_agent, station_model) = config.station(kitchn_core::Post::Cook);
    let agent = args.agent.or(station_agent).unwrap_or(Agent::Claude);
    let model = args.model.clone().or(station_model);
    let prefix = config.branch_prefix.clone();
    let branch = format!("{prefix}{}", slugify(&issue.title, 32));
    repo.git(&["fetch", "-q", "origin"])?;
    let (base, stack) = choose_base(&repo, &home, args.issue, &issue.body, args.base.clone())?;
    ensure_new_branch(&repo, &branch)?;

    let wt = home
        .root()
        .join("worktrees")
        .join(&repo.name)
        .join(format!("i{}", args.issue));
    let tdir = home.task_dir(&id);
    fs::create_dir_all(&tdir).with_context(|| format!("creating {}", tdir.display()))?;
    if let Some(parent) = wt.parent() {
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    let _ = fs::remove_file(tdir.join("report.md"));
    disk_check(&home);
    cook_worktree(&repo, &wt, &branch, &base)?;
    exclude_add(&wt, &format!("/{COOK_REPORT}"))?;

    let brief = render_brief(
        &home,
        &repo,
        &issue,
        &id,
        &wt,
        (&branch, &base),
        stack.as_ref(),
    )?;
    fs::write(tdir.join("brief.md"), &brief).context("writing the brief")?;

    let pane = Interactive {
        title: format!("cook #{}", args.issue),
        cwd: &wt,
        task_id: id.as_str(),
        agent,
        args: model
            .iter()
            .flat_map(|m| ["--model".to_owned(), m.clone()])
            .collect(),
        prompt: brief,
        place: repo_place(&rex, &repo.name)?,
    }
    .open(&rex, &home)?;

    let mut extra = BTreeMap::new();
    extra.insert("base".into(), base.into());
    // Kept from dishwash and clean until the owner decides on it.
    extra.insert("protected_at".into(), now_utc().into());
    if let Some(s) = &stack {
        extra.insert(
            "stack_on".into(),
            serde_json::json!({ "issue": s.issue, "branch": s.branch }),
        );
    }
    home.save(&TaskMeta {
        id: id.clone(),
        role: Role::Cook,
        repo: repo.slug.clone(),
        root: repo.root.clone(),
        worktree: Some(wt.clone()),
        agent,
        window: Some(pane.window),
        block: Some(pane.block.clone()),
        issue: Some(args.issue),
        pr: None,
        branch: Some(branch),
        subject: None,
        created_at: Some(now_utc()),
        released_at: None,
        done: None,
        extra,
    })?;
    if let Ok(m) = home.load(&id) {
        crate::activity::note(
            &home,
            &m,
            kitchn_core::ActivityKind::Event,
            &format!(
                "started with {agent}{} on {}",
                model
                    .as_deref()
                    .map_or_else(String::new, |m| format!(" ({m})")),
                m.branch.as_deref().unwrap_or("?")
            ),
        );
    }
    println!("{id}\t{}\t{}", pane.block, wt.display());

    after_start(&repo, args, agent, stack.as_ref());
    Ok(())
}
