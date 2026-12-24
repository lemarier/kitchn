//! `kitchn cook`: a cook for one issue or one written task, in its own
//! worktree and Rex tab.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use kitchn_core::{
    Agent, Briefs, COOK_REPORT, Card, Config, CookBrief, Home, Reader, Rex, RexCli, Role,
    StackInfo, TaskId, TaskMeta, install_standards, role_card, standards_for, state_of,
};

use crate::launch::{Interactive, kitchn_exe, repo_place, spawn_detached};
use crate::repo::{Repo, attempt_of, cook_worktree, exclude_add, next_suffix, run, slugify};
use crate::util::{now_utc, say};

/// The options of `kitchn cook`.
pub struct CookArgs<'a> {
    /// A folder inside the repository.
    pub dir: &'a Path,
    /// What to cook.
    pub order: Order,
    /// Which agent cooks (default: the cook station's).
    pub agent: Option<Agent>,
    /// `--model` for the agent (default: the cook station's).
    pub model: Option<String>,
    /// What the branch starts from, instead of the default or a stack.
    pub base: Option<String>,
}

type IssueView = crate::code_host::Issue;

/// What a cook works on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Order {
    /// An issue on the code host.
    Issue(u64),
    /// A task in the owner's words: no issue needed.
    Written(String),
}

impl Order {
    /// A number (`12`, `#12`) is an issue; any other text is a written task.
    ///
    /// # Errors
    /// When it is empty, or its words make no name.
    pub fn parse(what: &str) -> Result<Self> {
        let what = what.trim();
        if let Ok(n) = what.trim_start_matches('#').parse::<u64>() {
            return Ok(Self::Issue(n));
        }
        if slugify(what, 24).is_empty() {
            bail!("say what to cook: an issue number, or a task in a few words");
        }
        Ok(Self::Written(what.to_owned()))
    }

    /// The part of its task id, worktree and tab after the project:
    /// `i12`, or the task's first words.
    #[must_use]
    pub fn key(&self) -> String {
        match self {
            Self::Issue(n) => format!("i{n}"),
            Self::Written(text) => slugify(text, 24),
        }
    }

    /// From `kitchn cook`'s arguments: the task in a file, else the words given.
    ///
    /// # Errors
    /// When the file cannot be read or the order is empty.
    pub fn from_cli(what: Option<String>, from: Option<&Path>) -> Result<Self> {
        let what = match from {
            Some(path) => fs::read_to_string(path).with_context(|| {
                format!(
                    "cannot read the task from {} (check the path given to --from)",
                    path.display()
                )
            })?,
            None => what.unwrap_or_default(),
        };
        Self::parse(&what)
    }

    /// [`Self::from_cli`] run from `dir`: in a workspace, the repository
    /// comes from `--repo` or a `<repo>: ` prefix, and its checkout is the
    /// folder to cook in.
    ///
    /// # Errors
    /// As [`Self::from_cli`] and [`crate::workspace::pick`], and when
    /// `--repo` is not exactly a member's folder name.
    pub fn in_dir(
        dir: &Path,
        repo: Option<&str>,
        what: Option<String>,
        from: Option<&Path>,
    ) -> Result<(PathBuf, Self)> {
        let members = crate::workspace::members(dir);
        if members.is_empty() {
            if repo.is_some() {
                bail!("--repo is for a workspace (a folder of repositories)");
            }
            return Ok((dir.to_path_buf(), Self::from_cli(what, from)?));
        }
        let text = match from {
            Some(path) => fs::read_to_string(path).with_context(|| {
                format!(
                    "cannot read the task from {} (check the path given to --from)",
                    path.display()
                )
            })?,
            None => what.unwrap_or_default(),
        };
        // --repo names a member exactly: a part of a name could pick another
        // repository (`api` for `api-tools` once `api` is gone).
        if let Some(r) = repo {
            let names: Vec<&str> = members
                .iter()
                .filter_map(|m| m.file_name().and_then(|n| n.to_str()))
                .collect();
            if !names.contains(&r) {
                bail!(
                    "no repository {r} in this workspace; --repo takes one of {}",
                    names.join(", ")
                );
            }
        }
        let (checkout, rest) = crate::workspace::pick(&members, repo, text.trim())?;
        Ok((checkout, Self::parse(&rest)?))
    }

    /// The issue it works on; a written task as one.
    fn issue(&self, repo: &Repo) -> Result<IssueView> {
        match self {
            Self::Issue(n) => fetch_issue(repo, *n),
            Self::Written(text) => Ok(written_issue(text)),
        }
    }

    /// What its branch starts from: an issue may stack on another's branch;
    /// a written task starts from `base` or the default branch.
    fn base(
        &self,
        repo: &Repo,
        home: &Home,
        rex: &impl Rex,
        body: &str,
        base: Option<String>,
    ) -> Result<(String, Option<StackInfo>)> {
        match self {
            Self::Issue(n) => choose_base(repo, home, rex, *n, body, base),
            Self::Written(_) => Ok((base.unwrap_or_else(|| repo.default_base()), None)),
        }
    }

    /// Its tab's title: `cook #12`, `cook: apply the HAS`.
    #[must_use]
    pub fn tab(&self) -> String {
        match self {
            Self::Issue(n) => format!("cook #{n}"),
            Self::Written(text) => crate::launch::tab_label("cook", text),
        }
    }
}

/// A written task as the brief's issue: its first line as the title.
fn written_issue(text: &str) -> IssueView {
    let title = text.lines().next().unwrap_or(text).trim();
    IssueView {
        number: 0,
        title: crate::board_detail::clip(title, 80),
        body: text.to_owned(),
        open: true,
        url: String::new(),
    }
}

/// Refuses when the task id is open already: one live task per id.
pub fn refuse_open(home: &Home, rex: &impl Rex, id: &TaskId) -> Result<()> {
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

/// The suffix of a new attempt at the brief whose first task is
/// `name-key`: after the highest attempt that exists, in a task record or
/// in `others` (attempts its branches and worktrees show), never in a gap;
/// empty when none exists. Any attempt still working, blocked or starting
/// refuses the brief, as before; so does a record that cannot be read.
fn pick_suffix(
    home: &Home,
    rex: &impl Rex,
    name: &str,
    key: &str,
    others: impl IntoIterator<Item = u32>,
) -> Result<String> {
    let stem = format!("{name}-{key}");
    let mut taken: Vec<u32> = others.into_iter().collect();
    for id in home.task_ids()? {
        let Some(n) = attempt_of(&stem, id.as_str()) else {
            continue;
        };
        let m = home
            .load(&id)
            .with_context(|| format!("reading task {id}"))?;
        refuse_live(home, rex, &m)?;
        taken.push(n);
    }
    next_suffix(taken).with_context(|| format!("no attempt number is left after {stem}"))
}

/// The attempts of `stem` that names in `names` show.
fn attempts_in<'a>(stem: &'a str, names: impl IntoIterator<Item = &'a str>) -> Vec<u32> {
    names
        .into_iter()
        .filter_map(|n| attempt_of(stem, n))
        .collect()
}

/// Refuses a task that is not settled: one live task per brief.
fn refuse_live(home: &Home, rex: &impl Rex, m: &TaskMeta) -> Result<()> {
    if !m.is_open() {
        return Ok(());
    }
    let state = state_of(home, m, rex)?;
    if state.is_settled() {
        return Ok(());
    }
    bail!("task {} is already open ({state}); dishwash it first", m.id)
}

/// Warns before a new worktree when the disk is nearly full.
pub(crate) fn disk_check(home: &Home) {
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
    let min = Config::load(home).unwrap_or_default().min_free_gb;
    if let Some(gb) = free_gb.filter(|gb| *gb < min) {
        crate::human::warn(&format!(
            "only {gb}G free on the disk; each Rust cook can build several GB (kitchn clean frees space)"
        ));
    }
}

/// Picks the base: `--base`, else the one unmerged dependency's branch, else
/// the default branch. Refuses a dependency with no branch yet, or several.
fn choose_base(
    repo: &Repo,
    home: &Home,
    rex: &impl Rex,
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
        match repo.issue_branch(home, rex, d) {
            Some(b) => stacked.push(StackInfo {
                issue: Some(d),
                branch: b,
                ..StackInfo::default()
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
                    "branch {} not found locally or on origin (this cook is {})",
                    one.branch,
                    one.label()
                );
            };
            Ok((base, Some(one.clone())))
        }
        many => {
            let list: Vec<String> = many
                .iter()
                .map(|s| {
                    let issue = s.issue.map_or_else(String::new, |n| format!("#{n}:"));
                    format!("{issue}{}", s.branch)
                })
                .collect();
            bail!(
                "#{issue} depends on several unmerged branches ({}): pass --base with the one to build on",
                list.join(" ")
            )
        }
    }
}

/// The cook's brief, from the template; `adopted` for a cook that
/// continues a pull request (`kitchn adopt`).
pub(crate) fn render_brief(
    home: &Home,
    repo: &Repo,
    issue: &IssueView,
    id: &TaskId,
    wt: &Path,
    (branch, base): (&str, &str),
    (stack, adopted): (Option<&StackInfo>, Option<kitchn_core::AdoptedBrief>),
) -> Result<String> {
    let standards_dir = install_standards(home.root())?;
    let base_sha = run(
        "git",
        &["-C", &wt.display().to_string(), "rev-parse", "HEAD"],
        None,
    )?
    .trim()
    .to_owned();
    let memory =
        crate::memory::for_project_brief(home, &repo.project, kitchn_core::MemoryFile::Cook);
    Ok(Briefs::new()?.render(
        "cook.md",
        &CookBrief {
            subagent_cap: crate::launch::subagent_cap(home, wt, kitchn_core::RunRole::Cook),
            owner: Config::load(home).map(|c| c.owner).unwrap_or_default(),
            process_alert_minutes: Config::load(home).map_or(30, |c| c.process_alert_minutes),
            local_check_minutes: Config::load(home)
                .map_or(15, |c| c.for_project(&repo.project).local_check_minutes),
            slug: repo.slug.clone(),
            issue: (issue.number > 0).then_some(issue.number),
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
                    stacked: stack.is_some()
                        || adopted.as_ref().is_some_and(|a| a.parent.is_some()),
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
            host: repo.host.kind().to_owned(),
            skills: Config::load(home)
                .map(|c| c.for_project(&repo.project).skills)
                .unwrap_or_default(),
            adopted,
        },
        &memory,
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
    let issue = repo.host.issue(number)?;
    if !issue.open {
        bail!("issue #{number} is not open");
    }
    Ok(issue)
}

/// Refreshes the Cook picker's list, starts the repository's sous-chef if it
/// is not there, and tells the palette.
fn after_start(repo: &Repo, args: &CookArgs<'_>, agent: Agent, stack: Option<&StackInfo>) {
    let root = repo.root.display().to_string();
    // The Cook picker's list reads GitHub's issues.
    if let crate::code_host::CodeHost::GitHub { .. } = repo.host {
        spawn_detached(Path::new(&kitchn_exe()), &["next", "-C", &root, "--json"]);
    }
    spawn_detached(Path::new(&kitchn_exe()), &["souschef", "-C", &root]);
    let stacked = stack.map_or_else(String::new, |s| format!(", {}", s.label()));
    let tab = args.order.tab();
    say(&format!(
        "{tab} started with {agent}{stacked}: tab \"{tab}\" in {}",
        repo.name
    ));
}

/// What a cook is started with, before its attempt is chosen.
struct Plan<'a> {
    repo: &'a Repo,
    order: &'a Order,
    agent: Agent,
    branch_stem: String,
    base: String,
    /// Whether `--base` named it.
    base_given: bool,
    stack: Option<StackInfo>,
}

/// Chooses the cook's attempt and saves its record, starting, under the
/// house lock before anything is created: a second `kitchn cook` of the
/// same brief then sees it. Returns the record.
fn reserve(home: &Home, rex: &impl Rex, plan: &Plan<'_>) -> Result<TaskMeta> {
    let repo = plan.repo;
    let base_key = plan.order.key();
    let worktrees = home.root().join("worktrees").join(&repo.name);
    let _lock = home.lock()?;
    let folders: Vec<String> = fs::read_dir(&worktrees)
        .map(|d| {
            d.filter_map(|e| e.ok()?.file_name().into_string().ok())
                .collect()
        })
        .unwrap_or_default();
    // Local branches and origin's, as last fetched.
    let refs = repo.git(&[
        "for-each-ref",
        "--format=%(refname)",
        "refs/heads",
        "refs/remotes/origin",
    ])?;
    let branches = refs.lines().filter_map(|r| {
        r.strip_prefix("refs/heads/")
            .or_else(|| r.strip_prefix("refs/remotes/origin/"))
    });
    let mut others = attempts_in(&base_key, folders.iter().map(String::as_str));
    others.extend(attempts_in(&plan.branch_stem, branches));
    let suffix = pick_suffix(home, rex, &repo.name, &base_key, others)?;
    let key = format!("{base_key}{suffix}");
    let id = TaskId::fresh(&format!("{}-{key}", repo.name))?;
    let branch = format!("{}{suffix}", plan.branch_stem);
    if !suffix.is_empty() {
        crate::human::warn(&format!(
            "{}-{base_key} was cooked before; cooking this as {id} on branch {branch}",
            repo.name
        ));
    }
    let mut extra = BTreeMap::new();
    extra.insert("base".into(), plan.base.clone().into());
    // Kept from dishwash and clean until the owner decides on it.
    extra.insert("protected_at".into(), now_utc().into());
    if let Some(s) = &plan.stack {
        extra.insert(
            crate::stack::STACK_ON.into(),
            serde_json::to_value(s).context("recording the stack")?,
        );
    }
    if plan.base_given {
        extra.insert(crate::stack::BASE_GIVEN.into(), true.into());
    }
    let meta = TaskMeta {
        id,
        role: Role::Cook,
        repo: repo.slug.clone(),
        root: repo.root.clone(),
        worktree: Some(worktrees.join(&key)),
        agent: plan.agent,
        window: None,
        block: None,
        issue: match plan.order {
            Order::Issue(n) => Some(*n),
            Order::Written(_) => None,
        },
        pr: None,
        branch: Some(branch),
        subject: None,
        created_at: Some(now_utc()),
        released_at: None,
        done: None,
        extra,
    };
    home.save(&meta)?;
    Ok(meta)
}

/// Creates the reserved cook's worktree and brief and opens its pane.
fn start(
    home: &Home,
    rex: &RexCli,
    plan: &Plan<'_>,
    meta: &TaskMeta,
    issue: &IssueView,
    model: Option<&str>,
) -> Result<kitchn_core::Pane> {
    let repo = plan.repo;
    let branch = meta.branch.as_deref().unwrap_or_default();
    let wt = meta
        .worktree
        .as_deref()
        .context("a cook's record has its worktree")?;
    ensure_new_branch(repo, branch)?;
    let tdir = home.task_dir(&meta.id);
    kitchn_core::private::create_dir_all(&tdir)
        .with_context(|| format!("creating {}", tdir.display()))?;
    if let Some(parent) = wt.parent() {
        kitchn_core::private::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    disk_check(home);
    cook_worktree(repo, wt, branch, &plan.base)?;
    crate::identity::give_worktree(home, wt);
    if plan.stack.is_some() {
        let tip = run("git", &["rev-parse", "HEAD"], Some(wt))?;
        home.update(&meta.id, |m| crate::stack::put_on(m, tip.trim()))?;
    }
    exclude_add(wt, &format!("/{COOK_REPORT}"))?;
    let brief = render_brief(
        home,
        repo,
        issue,
        &meta.id,
        wt,
        (branch, &plan.base),
        (plan.stack.as_ref(), None),
    )?;
    kitchn_core::private::write(tdir.join("brief.md"), &brief).context("writing the brief")?;
    crate::warm::start(&meta.id, wt);
    Interactive {
        title: plan.order.tab(),
        cwd: wt,
        worker: crate::launch::Worker::new(
            &meta.id,
            kitchn_core::RunRole::Cook,
            plan.agent,
            model.map(str::to_owned),
        ),
        args: Vec::new(),
        prompt: brief,
        place: repo_place(rex, &repo.project)?,
    }
    .open(rex, home)
}

/// The cook's agent and model for a project's `config`: `agent` and
/// `model` given on the command line, else its cook station's.
pub(crate) fn cook_worker(
    config: &Config,
    agent: Option<Agent>,
    model: Option<String>,
) -> (Agent, Option<String>) {
    config.worker(kitchn_core::Post::Cook, agent, model, Agent::Claude)
}

/// `kitchn cook`.
pub fn run_cook(args: &CookArgs<'_>) -> Result<()> {
    let home = Home::from_env()?;
    let rex = RexCli::from_env();
    let repo = Repo::resolve(args.dir)?;
    let issue = args.order.issue(&repo)?;
    let config = Config::load(&home)?.for_project(&repo.project);
    let (agent, model) = cook_worker(&config, args.agent, args.model.clone());
    if repo.has_origin() {
        repo.git(&["fetch", "-q", "origin"])?;
    }
    let (base, stack) = args
        .order
        .base(&repo, &home, &rex, &issue.body, args.base.clone())?;
    let base_given = args.base.is_some();
    let (base, stack) = if base_given || stack.is_some() {
        (base, stack)
    } else {
        let text = format!("{}\n{}", issue.title, issue.body);
        crate::stack::at_start(&home, &repo, &text, base)?
    };
    let plan = Plan {
        repo: &repo,
        order: &args.order,
        agent,
        branch_stem: format!("{}{}", config.branch_prefix, slugify(&issue.title, 32)),
        base,
        base_given,
        stack,
    };
    let reserved = reserve(&home, &rex, &plan)?;
    // The reserved record may have changed meanwhile (a release, a
    // protection): only the launch's own fields are written.
    let pane = match start(&home, &rex, &plan, &reserved, &issue, model.as_deref()) {
        Ok(pane) => pane,
        // Its pane may run: the record stays starting.
        Err(e) if crate::launch::open_unconfirmed(&e) => {
            return Err(crate::launch::left_starting(&e, &reserved.id));
        }
        Err(e) => {
            home.update(&reserved.id, |m| {
                m.extra.insert(
                    kitchn_core::LAUNCH_FAILED.into(),
                    serde_json::Value::Bool(true),
                );
            })?;
            return Err(e);
        }
    };
    let (meta, ()) = home.update(&reserved.id, |m| {
        m.window = Some(pane.window);
        m.block = Some(pane.block.clone());
    })?;
    crate::activity::note(
        &home,
        &meta,
        kitchn_core::ActivityKind::Event,
        &format!(
            "started with {agent}{} on {}{}",
            model
                .as_deref()
                .map_or_else(String::new, |m| format!(" ({m})")),
            meta.branch.as_deref().unwrap_or("?"),
            plan.stack
                .as_ref()
                .map_or_else(String::new, |s| format!(", {}", s.label()))
        ),
    );
    let wt = meta.worktree.as_deref().unwrap_or(&repo.root);
    let look = crate::human::Look::stdout();
    if look.terminal {
        print!("{}", started(&look, &meta, wt));
    } else {
        // Scripts read this line.
        println!("{}\t{}\t{}", meta.id, pane.block, wt.display());
    }

    crate::jobs_pane::open(&home, &rex, &meta);
    crate::trust::accept_for_task(&home, &rex, &meta);
    after_start(&repo, args, agent, plan.stack.as_ref());
    Ok(())
}

/// What `kitchn cook` prints on a terminal once the cook started.
fn started(look: &crate::human::Look, meta: &TaskMeta, wt: &Path) -> String {
    use crate::human::Glyph;
    let what = crate::human::named(meta);
    let mut facts = vec![("task", meta.id.to_string())];
    if let Some(branch) = &meta.branch {
        facts.push((
            "branch",
            meta.extra_str("base")
                .map_or_else(|| branch.clone(), |b| format!("{branch} from {b}")),
        ));
    }
    if let Some(stack) = crate::stack::of(meta) {
        let label = stack.label();
        let on = label.strip_prefix("stacked ").unwrap_or(&label);
        facts.push((
            "stacked",
            if stack.files.is_empty() {
                on.to_owned()
            } else {
                format!("{on}: both change {}", stack.files.join(", "))
            },
        ));
    }
    facts.push(("worktree", look.path(wt)));
    facts.push((
        "tab",
        format!("open in Rex (kitchn peek {} to look in)", meta.id),
    ));
    crate::human::report(
        look,
        Glyph::Done,
        &format!("cooking {what}, with {}", meta.agent),
        &facts,
        "it pings at each milestone; kitchn board follows it",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_project_agent_default_launches_the_cook_with_no_model() {
        // The demo's reproducer: global cook claude sonnet, acme's codex gpt-6-sol.
        let mut global = Config::for_name("Dana");
        global.stations.cook.agent = Some(Agent::Claude);
        global.stations.cook.model = Some("sonnet".into());
        let mut acme = kitchn_core::ProjectConfig::default();
        acme.stations.cook.agent = Some(Agent::Codex);
        acme.stations.cook.model = Some("gpt-6-sol".into());
        global.projects.insert("acme".into(), acme);
        let launch = |c: &Config| {
            let (agent, model) = cook_worker(&c.for_project("acme"), None, None);
            (agent, crate::launch::model_args(model))
        };
        assert_eq!(
            launch(&global),
            (
                Agent::Codex,
                vec!["--model".to_owned(), "gpt-6-sol".to_owned()]
            )
        );
        // Setup's picker chose "agent default" for acme's cook, saved and read back.
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let mut chosen = global.for_project("acme");
        if let Some(p) = global.projects.get("acme") {
            let mut own = p.stations.clone();
            own.cook.model = Some(kitchn_core::AGENT_DEFAULT.into());
            chosen.stations = global.stations.overridden_by(&own);
            chosen.projects.entry("acme".into()).or_default().stations = own;
        }
        crate::setup::save_choice(&home, &mut global, Some("acme"), chosen)
            .unwrap_or_else(|e| unreachable!("{e}"));
        let read = Config::load(&home).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            launch(&read),
            (Agent::Codex, Vec::new()),
            "no --model sonnet"
        );
        // A model on the command line still wins.
        assert_eq!(
            cook_worker(&read.for_project("acme"), None, Some("nova-3".into())).1,
            Some("nova-3".into())
        );
    }

    #[test]
    fn a_cook_with_nothing_set_launches_with_kitchns_default_model() {
        let launch = |c: &Config, agent| {
            let (agent, model) = cook_worker(c, agent, None);
            (agent, crate::launch::model_args(model))
        };
        let fresh = Config::for_name("Dana");
        assert_eq!(
            launch(&fresh, None),
            (Agent::Claude, vec!["--model".to_owned(), "opus".to_owned()])
        );
        assert_eq!(
            launch(&fresh, Some(Agent::Codex)),
            (
                Agent::Codex,
                vec!["--model".to_owned(), "gpt-6-sol".to_owned()]
            )
        );
        let mut global = fresh;
        global.stations.cook.model = Some("fable".into());
        assert_eq!(
            launch(&global, None).1,
            vec!["--model".to_owned(), "fable".to_owned()],
            "the owner's setting wins"
        );
    }

    #[test]
    fn a_number_is_an_issue_and_words_are_a_task() {
        assert_eq!(Order::parse("12").ok(), Some(Order::Issue(12)));
        assert_eq!(Order::parse(" #7 ").ok(), Some(Order::Issue(7)));
        let task =
            Order::parse("Rename the export settings page").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(task.key(), "rename-the-export");
        assert_eq!(task.tab(), "cook: Rename the export settings");
        assert_eq!(Order::Issue(12).key(), "i12");
        assert_eq!(Order::Issue(12).tab(), "cook #12");
    }

    #[test]
    fn repo_names_a_workspace_member_exactly() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        for name in ["api", "api-tools"] {
            fs::create_dir_all(tmp.path().join(name).join(".git"))
                .unwrap_or_else(|e| unreachable!("{e}"));
        }
        let pick = |repo: &str| {
            Order::in_dir(tmp.path(), Some(repo), Some("#3".into()), None)
                .map(|(dir, order)| (dir.file_name().map(std::borrow::ToOwned::to_owned), order))
        };
        let (dir, order) = pick("api").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(dir.as_deref(), Some(std::ffi::OsStr::new("api")));
        assert_eq!(order, Order::Issue(3));
        // A part of a name is refused, not matched to the one it fits.
        let err = pick("tools")
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(
            err.starts_with("no repository tools in this workspace"),
            "{err}"
        );
        // Once api is gone, --repo api does not fall through to api-tools.
        fs::remove_dir_all(tmp.path().join("api")).unwrap_or_else(|e| unreachable!("{e}"));
        let err = pick("api").err().map(|e| e.to_string()).unwrap_or_default();
        assert_eq!(
            err,
            "no repository api in this workspace; --repo takes one of api-tools"
        );
        // Without --repo, a `<repo>: ` prefix still picks by part of a name.
        let (dir, _) = Order::in_dir(tmp.path(), None, Some("tools: #3".into()), None)
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(dir.file_name(), Some(std::ffi::OsStr::new("api-tools")));
    }

    /// Every pane idle: a task marked done reads done, any other working.
    struct Idle;
    impl Rex for Idle {
        fn program_status(
            &self,
            _: &kitchn_core::BlockId,
        ) -> kitchn_core::Result<Option<kitchn_core::ProgramStatus>> {
            Ok(Some(kitchn_core::ProgramStatus {
                records: vec![kitchn_core::StatusRecord {
                    id: None,
                    state: "idle".into(),
                    kind: None,
                    msg: None,
                }],
            }))
        }
        fn screen_tail(
            &self,
            _: &kitchn_core::BlockId,
            _: usize,
        ) -> kitchn_core::Result<Option<String>> {
            Ok(Some(String::new()))
        }
    }

    /// Saves a cook `shop-<key>`: marked done, released, or neither.
    fn save(home: &Home, key: &str, done: bool, released: bool) {
        let m = TaskMeta {
            id: TaskId::new(&format!("shop-{key}")).unwrap_or_else(|e| unreachable!("{e}")),
            role: Role::Cook,
            repo: "o/shop".into(),
            root: "/src/shop".into(),
            worktree: None,
            agent: Agent::Claude,
            window: None,
            block: Some(
                kitchn_core::BlockId::new("block:1").unwrap_or_else(|e| unreachable!("{e}")),
            ),
            issue: None,
            pr: None,
            branch: None,
            subject: None,
            created_at: None,
            released_at: released.then(|| "2026-12-18T10:00:00Z".to_owned()),
            done: done.then(|| kitchn_core::MarkedDone {
                at: "2026-12-18T10:00:00Z".into(),
                why: "merged".into(),
            }),
            extra: BTreeMap::new(),
        };
        home.save(&m).unwrap_or_else(|e| unreachable!("{e}"));
    }

    /// The next suffix for brief `shop-fix-login`, with `others` the
    /// attempts its branches and worktrees show.
    fn suffix(home: &Home, others: &[u32]) -> std::result::Result<String, String> {
        pick_suffix(home, &Idle, "shop", "fix-login", others.iter().copied())
            .map_err(|e| e.to_string())
    }

    #[test]
    fn a_first_cook_takes_the_key_itself() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        // Other tasks of the repository are not attempts of this brief.
        save(&home, "fix-login-page", true, false);
        save(&home, "fix-login-inspect-1", true, false);
        assert_eq!(suffix(&home, &[]), Ok(String::new()));
    }

    #[test]
    fn a_settled_brief_takes_the_highest_attempt_plus_one() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        save(&home, "fix-login", true, false);
        assert_eq!(suffix(&home, &[]), Ok("-2".into()));
        // -2 released, a -3 branch left on origin: -4.
        save(&home, "fix-login-2", false, true);
        assert_eq!(suffix(&home, &[3]), Ok("-4".into()));
        // Gaps are never filled: only -5's worktree left, -6 next.
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        assert_eq!(suffix(&home, &[5]), Ok("-6".into()));
        // The first attempt's branch alone (record dishwashed): -2.
        assert_eq!(suffix(&home, &[1]), Ok("-2".into()));
    }

    #[test]
    fn any_live_attempt_refuses_the_brief() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        save(&home, "fix-login", false, false);
        assert_eq!(
            suffix(&home, &[]),
            Err("task shop-fix-login is already open (working); dishwash it first".into())
        );
        // Settled itself, -2 gone, -3 working: refused on -3.
        save(&home, "fix-login", true, false);
        save(&home, "fix-login-3", false, false);
        assert_eq!(
            suffix(&home, &[]),
            Err("task shop-fix-login-3 is already open (working); dishwash it first".into())
        );
    }

    #[test]
    fn an_unreadable_attempt_is_an_error() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        save(&home, "fix-login", true, false);
        let id = TaskId::new("shop-fix-login-2").unwrap_or_else(|e| unreachable!("{e}"));
        fs::create_dir_all(home.task_dir(&id)).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(home.task_dir(&id).join("meta.json"), "{\"id\":")
            .unwrap_or_else(|e| unreachable!("{e}"));
        let err = suffix(&home, &[]).err().unwrap_or_default();
        assert!(err.starts_with("reading task shop-fix-login-2"), "{err}");
    }

    #[test]
    fn branches_and_worktrees_show_attempts_by_name() {
        let names = [
            "fix-login",
            "fix-login-4",
            "fix-login-page",
            "other",
            "fix-login-0",
        ];
        assert_eq!(attempts_in("fix-login", names), [1, 4]);
        assert!(attempts_in("fix-login", []).is_empty());
    }

    #[test]
    fn a_reserved_attempt_refuses_a_second_cook_of_the_brief() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("home"));
        let root = tmp.path().join("shop");
        fs::create_dir_all(&root).unwrap_or_else(|e| unreachable!("{e}"));
        run("git", &["init", "-q", "-b", "main"], Some(&root))
            .unwrap_or_else(|e| unreachable!("{e}"));
        // A -2 branch from an earlier attempt, its record gone.
        run(
            "git",
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "tag.gpgsign=false",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "i",
            ],
            Some(&root),
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        run("git", &["branch", "d/fix-login-2"], Some(&root))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let repo = Repo {
            root: root.clone(),
            name: "shop".into(),
            project: "shop".into(),
            slug: "o/shop".into(),
            host: crate::code_host::CodeHost::Local {
                name: "shop".into(),
            },
        };
        let order = Order::Written("fix login".into());
        let plan = Plan {
            repo: &repo,
            order: &order,
            agent: Agent::Claude,
            branch_stem: "d/fix-login".into(),
            base: "main".into(),
            base_given: false,
            stack: None,
        };
        save(&home, "fix-login", true, false);
        let meta = reserve(&home, &Idle, &plan).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(meta.id.as_str(), "shop-fix-login-3");
        assert_eq!(meta.branch.as_deref(), Some("d/fix-login-3"));
        assert_eq!(
            meta.worktree,
            Some(home.root().join("worktrees/shop/fix-login-3"))
        );
        // Saved before anything else exists: it reads as starting.
        let saved = home.load(&meta.id).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(saved.block, None);
        assert!(!home.root().join("worktrees/shop/fix-login-3").exists());
        // A second cook of the brief meanwhile is refused, not given -4.
        let err = reserve(&home, &Idle, &plan).err().map(|e| e.to_string());
        assert_eq!(
            err.as_deref(),
            Some("task shop-fix-login-3 is already open (starting); dishwash it first")
        );
    }

    #[test]
    fn an_empty_order_is_refused() {
        assert!(Order::parse("  ").is_err());
        assert!(Order::parse("!!! ???").is_err());
    }

    #[test]
    fn a_written_task_reads_as_its_brief_issue() {
        let i = written_issue("Rename the export settings page\n\nKeep the old URL working.");
        assert_eq!(
            (i.number, i.title.as_str(), i.open),
            (0, "Rename the export settings page", true)
        );
        assert!(i.body.contains("Keep the old URL working."));
    }

    #[test]
    fn a_terminal_sees_what_started_and_where() {
        let meta: TaskMeta = serde_json::from_value(serde_json::json!({
            "id": "shop-i45", "role": "cook", "repo": "acme/shop", "root": "/r",
            "agent": "claude", "issue": 45, "branch": "dana/retry-failed-webhooks",
            "base": "main",
        }))
        .unwrap_or_else(|e| unreachable!("{e}"));
        let look = crate::human::Look::plain("2026-12-18T15:00:00Z", "/Users/dana");
        assert_eq!(
            started(
                &look,
                &meta,
                Path::new("/Users/dana/.kitchn-rex/worktrees/shop/i45")
            ),
            "cooking #45 retry failed webhooks, with claude\n\
             \n\
             \x20 task      shop-i45\n\
             \x20 branch    dana/retry-failed-webhooks from main\n\
             \x20 worktree  ~/.kitchn-rex/worktrees/shop/i45\n\
             \x20 tab       open in Rex (kitchn peek shop-i45 to look in)\n\
             \n\
             next: it pings at each milestone; kitchn board follows it\n"
        );
    }

    #[test]
    fn the_cook_brief_reads_the_installed_standards() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("home"));
        let wt = tmp.path().join("wt");
        fs::create_dir_all(&wt).unwrap_or_else(|e| unreachable!("{e}"));
        let git =
            |args: &[&str]| run("git", args, Some(&wt)).unwrap_or_else(|e| unreachable!("{e}"));
        git(&["init", "-q", "-b", "main"]);
        git(&[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.org",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "a",
        ]);
        let repo = Repo {
            root: wt.clone(),
            name: "app".into(),
            project: "app".into(),
            slug: "acme/app".into(),
            host: crate::code_host::CodeHost::from_repo("acme/app", PathBuf::from("gh")),
        };
        let id = TaskId::new("app-fix-it").unwrap_or_else(|e| unreachable!("{e}"));
        let text = render_brief(
            &home,
            &repo,
            &written_issue("Fix it"),
            &id,
            &wt,
            ("acme/fix-it", "origin/main"),
            (None, None),
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        let dir = tmp.path().join("home").join("standards");
        assert!(dir.join("working.md").is_file());
        assert!(
            text.contains(&format!("{}/working.md", dir.display())),
            "the brief lists the installed standards: {text}"
        );
        for gone in ["skills-sync", ".origin89", "origin89-"] {
            assert!(!text.contains(gone), "brief still names {gone:?}");
        }
    }
}
