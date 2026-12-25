//! `kitchn plan issues`: a plan's issues, from its `issues.json` (written by
//! the gardener, or extracted from `plan.md` with `--extract`), listed or
//! created in dependency order with a tracking issue. The owner approves
//! the creation in the palette, or answers the gardener's approval request
//! (`--ask`) on the board's Questions tab: the gardener's `--create` reads
//! that answer once and goes ahead only on "do all of it" for the very list
//! asked about.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use kitchn_core::{
    Agent, Home, Launch, PLAN_DIR, Place, RexCli, Role, SplitDirection, TaskId, TaskMeta, collect,
};
use serde::{Deserialize, Serialize};

use crate::code_host::CodeHost;
use crate::launch::{kitchn_exe, repo_place, tab_command, tab_env};
use crate::util::say;

/// What `kitchn plan issues` does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Print each issue's key and title.
    List,
    /// Write `issues.json` from `plan.md` with a read-only Claude run.
    Extract {
        /// Run here, in this terminal, instead of in a pane of the plan's tab.
        here: bool,
    },
    /// Ask the owner, on the board, to approve creating them.
    Ask,
    /// Create the issues and a tracking issue.
    Create,
}

/// One issue a plan proposes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Planned {
    /// Its key in the plan (`"1"`).
    pub key: String,
    /// Its title.
    pub title: String,
    /// Its text, in Markdown.
    #[serde(default)]
    pub body: String,
    /// Labels to give it.
    #[serde(default)]
    pub labels: Vec<String>,
    /// Keys of earlier issues it waits on.
    #[serde(default)]
    pub depends_on: Vec<String>,
}

/// An issue created from a plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Created {
    /// Its key in the plan.
    pub key: String,
    /// Its title.
    pub title: String,
    /// Its number on the code host.
    pub number: u64,
    /// Its page.
    pub url: String,
    /// Keys of the plan issues it waits on.
    pub depends_on: Vec<String>,
}

/// The creation record's file name in the task folder.
const CREATED: &str = "issues-created.json";

/// `issues-created.json`: what was created, kept as soon as each issue is,
/// so a run that stops part way is never repeated into duplicates.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    /// The issues, in creation order.
    pub issues: Vec<Created>,
    /// The tracking issue's page, once created.
    #[serde(default)]
    pub tracking: Option<String>,
    /// Sub-issue or blocked-by links the code host refused (GitHub).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unlinked: Vec<String>,
}

/// A plan's issue list, checked: at least one issue, keys and titles not
/// empty, keys unique, and each dependency naming an earlier key.
///
/// # Errors
/// When the text is not such a list.
pub fn parse_issues(text: &str) -> Result<Vec<Planned>> {
    let items: Vec<Planned> =
        serde_json::from_str(text).context("issues.json is not a list of issues")?;
    if items.is_empty() {
        bail!("the issue list is empty");
    }
    let mut seen = BTreeSet::new();
    for item in &items {
        if item.key.trim().is_empty() || item.title.trim().is_empty() {
            bail!("every issue needs a key and a title");
        }
        // The palette reads `key<TAB>title` lines and sends keys back comma separated.
        if item.key.contains([',', '\t', '\n', '\r', ' ']) {
            bail!("key {:?} has a comma, a space or a line break", item.key);
        }
        if item.title.contains(['\t', '\n', '\r']) {
            bail!("the title of {} has a tab or a line break", item.key);
        }
        // One label approved is one label applied: never split by the host.
        crate::issue::check_labels(&item.labels)
            .with_context(|| format!("the labels of issue {}", item.key))?;
        if let Some(d) = item.depends_on.iter().find(|d| !seen.contains(d.as_str())) {
            bail!(
                "issue {} depends on {d}, which is not an earlier issue in the list",
                item.key
            );
        }
        if !seen.insert(item.key.as_str()) {
            bail!("key {} is used twice", item.key);
        }
    }
    Ok(items)
}

/// The issue list in a model's answer: without Markdown code fences.
///
/// # Errors
/// As [`parse_issues`].
pub fn parse_answer(raw: &str) -> Result<Vec<Planned>> {
    let text: String = raw
        .lines()
        .filter(|l| !l.trim_start().starts_with("```"))
        .collect::<Vec<_>>()
        .join("\n");
    parse_issues(&text)
}

/// The issues `--only` picks (all without it), in plan order.
///
/// # Errors
/// When it names a key the plan does not have, or picks nothing.
pub fn select<'a>(
    items: &'a [Planned],
    only: Option<&BTreeSet<String>>,
) -> Result<Vec<&'a Planned>> {
    let Some(only) = only else {
        return Ok(items.iter().collect());
    };
    if let Some(k) = only.iter().find(|k| !items.iter().any(|i| &i.key == *k)) {
        bail!("the plan has no issue {k}");
    }
    let picked: Vec<&Planned> = items.iter().filter(|i| only.contains(&i.key)).collect();
    if picked.is_empty() {
        bail!("nothing selected");
    }
    Ok(picked)
}

/// `--only 1,3` as keys.
///
/// # Errors
/// When it holds no key.
pub fn parse_only(text: &str) -> Result<BTreeSet<String>> {
    let keys: BTreeSet<String> = text
        .split(',')
        .map(str::trim)
        .filter(|k| !k.is_empty())
        .map(str::to_owned)
        .collect();
    if keys.is_empty() {
        bail!("--only needs issue keys, comma separated");
    }
    Ok(keys)
}

/// A dependency as the issue it became (`#12`), else as the plan item
/// that was not created.
fn named_after(d: &str, created: &[Created]) -> String {
    created.iter().find(|c| c.key == d).map_or_else(
        || format!("plan item {d} (not created)"),
        |c| format!("#{}", c.number),
    )
}

/// Each dependency as the issue it became, else as the plan item that was
/// not created.
fn after(depends_on: &[String], created: &[Created]) -> Vec<String> {
    depends_on.iter().map(|d| named_after(d, created)).collect()
}

/// An issue's text: the plan's body, then its "Depends on" line.
#[must_use]
pub fn issue_body(item: &Planned, created: &[Created]) -> String {
    body_with(item, |d| named_after(d, created))
}

/// [`issue_body`] with each dependency named by `name`.
fn body_with(item: &Planned, name: impl Fn(&str) -> String) -> String {
    let deps: Vec<String> = item.depends_on.iter().map(|d| name(d)).collect();
    let body = item.body.trim_end();
    match (body.is_empty(), deps.is_empty()) {
        (_, true) => body.to_owned(),
        (true, false) => format!("Depends on: {}\n", deps.join(", ")),
        (false, false) => format!("{body}\n\nDepends on: {}\n", deps.join(", ")),
    }
}

/// The tracking issue's title: the goal's first line, without links, cut to 70.
#[must_use]
pub fn tracking_title(goal: &str) -> String {
    let first = goal.lines().next().unwrap_or_default();
    let words: Vec<&str> = first
        .split_whitespace()
        .filter(|w| !w.contains("://"))
        .collect();
    format!(
        "Plan: {}",
        words.join(" ").chars().take(70).collect::<String>()
    )
}

/// The tracking issue's text: the goal and a checklist of the issues.
#[must_use]
pub fn tracking_body(goal: &str, created: &[Created]) -> String {
    let rows: Vec<(String, &str, Vec<String>)> = created
        .iter()
        .map(|c| {
            (
                format!("#{}", c.number),
                c.title.as_str(),
                after(&c.depends_on, created),
            )
        })
        .collect();
    tracking_text(goal, &rows)
}

/// The tracking issue's text from its rows: each issue's number, title and
/// what it comes after.
fn tracking_text(goal: &str, rows: &[(String, &str, Vec<String>)]) -> String {
    let lines = rows
        .iter()
        .map(|(number, title, deps)| {
            let after = if deps.is_empty() {
                String::new()
            } else {
                format!(" (after {})", deps.join(", "))
            };
            format!("- [ ] {number} {title}{after}\n")
        })
        .collect::<Vec<_>>()
        .concat();
    format!("{}\n\n## Issues\n\n{lines}", goal.trim_end())
}

/// How the approval names an issue before it has a number.
fn placeholder(key: &str) -> String {
    format!("#<issue {key}>")
}

/// What [`placeholder`] means, for the owner.
const LEGEND: &str = "#<issue K> stands for the number plan issue K gets once created.";

/// `outcome.md` after the issues are created.
#[must_use]
pub fn outcome(record: &Record) -> String {
    let issues = record
        .issues
        .iter()
        .map(|c| format!("- #{} {}\n", c.number, c.title))
        .collect::<Vec<_>>()
        .concat();
    let tracking = record
        .tracking
        .as_ref()
        .map_or_else(String::new, |t| format!("- Tracking: {t}\n"));
    let unlinked = if record.unlinked.is_empty() {
        String::new()
    } else {
        format!("- Links not made: {}\n", record.unlinked.join("; "))
    };
    format!(
        "Outcome: approved; issues created by kitchn plan issues.\n\n{issues}{tracking}{unlinked}"
    )
}

/// A plan task, its folder, and its plan folder in the worktree.
struct Plan {
    meta: TaskMeta,
    tdir: PathBuf,
    pdir: PathBuf,
}

impl Plan {
    fn load(home: &Home, id: &str) -> Result<Self> {
        let id = TaskId::new(id)?;
        let meta = home.load(&id)?;
        if meta.role != Role::Gardener {
            bail!("{id} is not a plan");
        }
        let wt = meta.worktree.clone().context("the plan has no worktree")?;
        let meta = collect(home, &meta)?;
        Ok(Self {
            tdir: home.task_dir(&id),
            pdir: wt.join(PLAN_DIR),
            meta,
        })
    }

    /// The plan's outcome, once its issues were created or declined.
    fn outcome(&self) -> Option<PathBuf> {
        [
            self.pdir.join("outcome.md"),
            self.tdir.join("plan/outcome.md"),
        ]
        .into_iter()
        .find(|p| p.exists())
    }

    /// Why the plan cannot take an approval now, if it cannot: released,
    /// already settled with an outcome, or its gardener's pane not running
    /// (`pane_runs`), so no answer could reach it.
    fn not_askable(&self, pane_runs: bool) -> Option<String> {
        let id = &self.meta.id;
        if !self.meta.is_open() {
            return Some(format!(
                "{id} is released: its plan can no longer create issues"
            ));
        }
        if let Some(path) = self.outcome() {
            return Some(format!(
                "the plan already has an outcome: {}",
                path.display()
            ));
        }
        match CodeHost::from_repo(&self.meta.repo, crate::account::gh_program()) {
            CodeHost::Local { .. } => {
                return Some(format!(
                    "{id} plans a repository with no code host: there are no issues to create"
                ));
            }
            CodeHost::GitHub { .. } | CodeHost::GitLab { .. } | CodeHost::Azure(_) => {}
        }
        let created = self.tdir.join(CREATED);
        if created.exists() {
            return Some(format!(
                "{id}'s creation was interrupted: {} lists what was created, with no outcome; \
                 the owner settles it from that record, never with another approval",
                created.display()
            ));
        }
        if !pane_runs {
            return Some(format!(
                "{id}'s gardener is not running, so no answer would reach it: \
                 start the plan again with kitchn plan, then ask"
            ));
        }
        None
    }

    /// The plan's current `issues.json`, in its worktree (see [`current_list`]).
    fn issues(&self) -> Result<Vec<Planned>> {
        current_list(
            &self.pdir.join("issues.json"),
            &self.tdir.join("plan/issues.json"),
            &self.meta.id,
        )
    }
}

/// The issue list the plan proposes now: the worktree's `issues.json`,
/// which must exist, not be a link, and match the collected copy (a
/// collected copy can outlive a list the gardener withdrew).
///
/// # Errors
/// When it is missing, a link, different from the collected copy, or not a
/// valid list.
pub fn current_list(current: &Path, collected: &Path, id: &TaskId) -> Result<Vec<Planned>> {
    if fs::symlink_metadata(current).is_ok_and(|m| m.file_type().is_symlink()) {
        bail!("{} is a link; refusing to read it", current.display());
    }
    let text = fs::read_to_string(current).unwrap_or_default();
    if text.trim().is_empty() {
        bail!("no issues.json for {id} in its worktree (run with --extract)");
    }
    if fs::read_to_string(collected).ok().as_deref() != Some(text.as_str()) {
        bail!(
            "{} differs from the collected copy {}; list the plan again",
            current.display(),
            collected.display()
        );
    }
    parse_issues(&text).with_context(|| format!("reading {}", current.display()))
}

/// Whether `meta`'s pane is open in Rex: `false` only when it has none or
/// Rex confirms it is gone.
///
/// # Errors
/// When Rex cannot tell (no server, a timeout): never read as gone.
fn pane_runs(rex: &RexCli, meta: &TaskMeta) -> Result<bool> {
    match &meta.block {
        Some(block) => rex
            .pane_exists(block)
            .with_context(|| format!("cannot tell whether {}'s pane runs", meta.id)),
        None => Ok(false),
    }
}

/// How long `kitchn plan waiting` waits for Rex about one plan: the palette
/// gives the whole list 20 seconds.
const PANE_BUDGET: Duration = Duration::from_secs(5);

/// A plan the owner can ask about from the palette.
#[derive(Debug, Serialize)]
struct Waiting {
    id: String,
    goal: String,
    repo: String,
}

/// What `kitchn plan waiting` prints.
#[derive(Debug, Default, Serialize)]
struct Offered {
    /// The plans that can take an approval.
    plans: Vec<Waiting>,
    /// Why each of the others that may wait could not be told.
    unknown: Vec<String>,
}

/// The open plans that can take an approval, `runs` telling whether a
/// gardener's pane does. It is asked only about a plan nothing else rules
/// out. A plan or a record that cannot be read is named with the rest.
///
/// # Errors
/// When the tasks cannot be listed, or no plan is known to wait and some are
/// unknown: never an empty list then.
fn offered(home: &Home, runs: impl Fn(&TaskMeta) -> Result<bool>) -> Result<Offered> {
    let (tasks, unreadable) = home.open_tasks()?;
    let mut offered = Offered {
        // Any of them may be a waiting plan.
        unknown: unreadable.iter().map(ToString::to_string).collect(),
        ..Offered::default()
    };
    for meta in tasks.iter().filter(|m| m.role == Role::Gardener) {
        let look = || -> Result<Option<Waiting>> {
            let plan = Plan::load(home, meta.id.as_str())
                .with_context(|| format!("reading the plan {}", meta.id))?;
            let waits = plan.not_askable(true).is_none() && runs(&plan.meta)?;
            Ok(waits.then(|| Waiting {
                id: plan.meta.id.to_string(),
                goal: plan.meta.extra_str("goal").unwrap_or_default(),
                repo: plan.meta.repo.clone(),
            }))
        };
        match look() {
            Ok(waiting) => offered.plans.extend(waiting),
            Err(e) => offered.unknown.push(format!("{e:#}")),
        }
    }
    if offered.plans.is_empty() && !offered.unknown.is_empty() {
        bail!(
            "the waiting plans are unknown: {}",
            offered.unknown.join("; ")
        );
    }
    Ok(offered)
}

/// `kitchn plan waiting`: the plans whose gardener runs and that have no
/// outcome yet, and those it cannot tell of, as JSON, for the palette.
pub fn run_waiting() -> Result<()> {
    let home = Home::from_env()?;
    let rex = RexCli::from_env();
    let offered = offered(&home, |meta| pane_runs(&rex.within(PANE_BUDGET), meta))?;
    println!("{}", serde_json::to_string(&offered)?);
    Ok(())
}

/// `kitchn plan issues`.
pub fn run(id: &str, mode: Mode, only: Option<&str>) -> Result<()> {
    let home = Home::from_env()?;
    let plan = Plan::load(&home, id)?;
    match mode {
        Mode::List => {
            for i in plan.issues()? {
                println!("{}\t{}", i.key, i.title);
            }
            Ok(())
        }
        Mode::Extract { here: false } => extract_in_pane(&home, &plan),
        Mode::Extract { here: true } => extract_here(&home, &plan),
        Mode::Ask => {
            let only = only.map(parse_only).transpose()?;
            ask(&home, plan, only.as_ref())
        }
        Mode::Create => create(&home, &plan),
    }
}

/// The changes creating `picked` makes, each with the full text it posts
/// (issue numbers as [`placeholder`]s), for the owner; and the same as the
/// approval compares them.
fn changes(plan: &Plan, picked: &[&Planned], github: bool) -> (Vec<String>, serde_json::Value) {
    let goal = plan.meta.extra_str("goal").unwrap_or_default();
    let keys: BTreeSet<&str> = picked.iter().map(|i| i.key.as_str()).collect();
    let name = |d: &str| {
        if keys.contains(d) {
            placeholder(d)
        } else {
            format!("plan item {d} (not created)")
        }
    };
    let issues: Vec<serde_json::Value> = picked
        .iter()
        .map(|i| {
            serde_json::json!({
                "key": i.key,
                "title": i.title,
                "labels": i.labels,
                "body": body_with(i, name),
            })
        })
        .collect();
    let mut lines: Vec<String> = picked
        .iter()
        .map(|i| {
            let labels = if i.labels.is_empty() {
                String::new()
            } else {
                format!(" with labels {}", i.labels.join(", "))
            };
            let body = body_with(i, name);
            let body = if body.trim().is_empty() {
                ", with no body".to_owned()
            } else {
                format!(", with this body:\n\n{body}")
            };
            format!(
                "create issue {} \"{}\"{labels}{body}",
                placeholder(&i.key),
                i.title
            )
        })
        .collect();
    let rows: Vec<(String, &str, Vec<String>)> = picked
        .iter()
        .map(|i| {
            (
                placeholder(&i.key),
                i.title.as_str(),
                i.depends_on.iter().map(|d| name(d)).collect(),
            )
        })
        .collect();
    let tracking = tracking_title(&goal);
    let tracking_text = tracking_text(&goal, &rows);
    lines.push(format!(
        "create the tracking issue \"{tracking}\", with this body:\n\n{tracking_text}"
    ));
    let github_links: Vec<String> = if github {
        picked
            .iter()
            .flat_map(|i| {
                let child = placeholder(&i.key);
                std::iter::once(format!("make {child} a sub-issue of the tracking issue")).chain(
                    i.depends_on
                        .iter()
                        .filter(|d| keys.contains(d.as_str()))
                        .map(move |d| format!("mark {child} as blocked by {}", placeholder(d))),
                )
            })
            .collect()
    } else {
        Vec::new()
    };
    lines.extend(github_links.iter().cloned());
    let payload = serde_json::json!({
        "repo": plan.meta.repo,
        "issues": issues,
        "tracking": {"title": tracking, "body": tracking_text},
        "links": github_links,
    });
    (lines, payload)
}

/// Where a plan's issues go: its project, and the repository its record
/// names (the code host `--create` writes to).
fn destination(home: &Home, plan: &Plan) -> crate::approval::Destination {
    crate::approval::Destination {
        project: crate::workspace::project_of(home, &plan.meta.root),
        repo: plan.meta.repo.clone(),
    }
}

/// Whether the caller is `plan`'s own gardener: its tab names the plan's
/// task (the run is checked against the request).
fn is_gardener(home: &Home, plan: &Plan) -> Result<bool> {
    let caller = crate::memory::Caller::of(home, std::env::var("KR_TASK").ok().as_deref())?;
    Ok(match caller {
        crate::memory::Caller::Worker(meta) => meta.id == plan.meta.id,
        crate::memory::Caller::Owner | crate::memory::Caller::SousChef { .. } => false,
    })
}

/// `--ask`: the plan's gardener, or the owner from the palette, asks for
/// the owner's approval of the selected issues on the board. The answer is
/// typed into the gardener's tab, which creates them on "do all of it".
fn ask(home: &Home, mut plan: Plan, only: Option<&BTreeSet<String>>) -> Result<()> {
    let caller = crate::memory::Caller::of(home, std::env::var("KR_TASK").ok().as_deref())?;
    let allowed = match &caller {
        crate::memory::Caller::Owner => true,
        crate::memory::Caller::Worker(meta) => meta.id == plan.meta.id,
        crate::memory::Caller::SousChef { .. } => false,
    };
    if !allowed {
        bail!(
            "only {}'s gardener or the owner asks for approval of its issues",
            plan.meta.id
        );
    }
    // The gardener asking from its pane runs; the owner's pick needs it to.
    let pane_runs = match caller {
        crate::memory::Caller::Owner => pane_runs(&RexCli::from_env(), &plan.meta)?,
        crate::memory::Caller::Worker(_) | crate::memory::Caller::SousChef { .. } => true,
    };
    if let Some(why) = plan.not_askable(pane_runs) {
        bail!("{why}; nothing asked");
    }
    let host = CodeHost::from_repo(&plan.meta.repo, crate::account::gh_program());
    let github = match host {
        CodeHost::GitHub { .. } => true,
        CodeHost::GitLab { .. } | CodeHost::Azure(_) => false,
        CodeHost::Local { .. } => bail!(
            "{} has no code host: there is nowhere to create issues",
            plan.meta.repo
        ),
    };
    let items = plan.issues()?;
    let picked = select(&items, only)?;
    let (lines, payload) = changes(&plan, &picked, github);
    let what = format!(
        "creating {} issue(s) from plan {} in {}",
        picked.len(),
        plan.meta.id,
        plan.meta.repo
    );
    let destination = destination(home, &plan);
    let q = crate::approval::request(
        home,
        &mut plan.meta,
        (&what, Some(LEGEND)),
        &destination,
        &lines,
        payload,
    )?;
    print!(
        "{}",
        crate::ask::asked_line(&format!(
            "{} as Q{}, on the board's Questions tab",
            crate::ask::owner(home),
            q.n
        ))
    );
    Ok(())
}

/// The plan keys the latest approval request names.
fn requested_keys(home: &Home, plan: &Plan) -> Result<BTreeSet<String>> {
    let asked = crate::approval::requested(home, &plan.meta.id)?;
    let keys: BTreeSet<String> = asked["issues"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|i| i["key"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    if keys.is_empty() {
        bail!(
            "the approval request of {} names no issue: ask again",
            plan.meta.id
        );
    }
    Ok(keys)
}

/// Opens the extraction beside the plan, where the owner can watch it.
fn extract_in_pane(home: &Home, plan: &Plan) -> Result<()> {
    if fs::read_to_string(plan.tdir.join("plan/plan.md"))
        .unwrap_or_default()
        .trim()
        .is_empty()
    {
        bail!("{} has no plan.md yet", plan.meta.id);
    }
    let rex = RexCli::from_env();
    let wt = plan
        .meta
        .worktree
        .clone()
        .context("the plan has no worktree")?;
    let place = match (&plan.meta.block, &plan.meta.window) {
        (Some(block), Some(window)) if rex.pane_exists(block)? => Place::Split {
            anchor: block.clone(),
            window: window.clone(),
            direction: SplitDirection::Below,
            ratio: 40,
        },
        _ => repo_place(&rex, &crate::workspace::project_of_root(&plan.meta.root))?,
    };
    let args: Vec<String> = [
        "plan",
        "issues",
        plan.meta.id.as_str(),
        "--extract",
        "--here",
    ]
    .map(String::from)
    .to_vec();
    rex.open(&Launch {
        title: "issues from plan".into(),
        cwd: wt.clone(),
        env: tab_env(home, plan.meta.id.as_str(), &wt)?,
        command: tab_command(&kitchn_exe(), &args),
        place,
    })?;
    say(
        "Extracting the issues in a pane of the plan's tab; a notification follows when they are ready",
    );
    Ok(())
}

/// The prompt that turns a plan into an issue list.
fn extract_prompt(plan_md: &str) -> String {
    format!(
        "Turn the plan below into a JSON array of issues, in dependency order.\n\
         Each element: {{\"key\": \"1\", \"title\": \"...\", \"body\": \"<markdown: problem, scope\n\
         and out of scope, acceptance criteria, verification, files involved>\",\n\
         \"labels\": [], \"depends_on\": [\"<keys of earlier issues>\"]}}.\n\
         Use only issues the plan lists; do not invent or merge any. Output only the JSON.\n\n\
         <plan>\n{plan_md}\n</plan>\n"
    )
}

/// Runs the extraction in this terminal and writes `issues.json`.
fn extract_here(home: &Home, plan: &Plan) -> Result<()> {
    let plan_md = fs::read_to_string(plan.tdir.join("plan/plan.md")).unwrap_or_default();
    if plan_md.trim().is_empty() {
        bail!("{} has no plan.md yet", plan.meta.id);
    }
    let wt = plan
        .meta
        .worktree
        .clone()
        .context("the plan has no worktree")?;
    let dir = plan.tdir.join("extract");
    kitchn_core::private::create_dir_all(&dir)
        .with_context(|| format!("creating {}", dir.display()))?;
    let out = dir.join("issues.txt");
    let _ = fs::remove_file(&out);
    // The gardener's work, on Claude: its stream is what is read back.
    let worker = crate::launch::Worker::at_post(
        &crate::launch::project_config(home, &plan.meta.root)?,
        kitchn_core::Post::Gardener,
        &plan.meta.id,
        (Some(Agent::Claude), None),
        Agent::Claude,
    );
    let run = crate::headless::Run {
        agent: worker.agent,
        id: Some(worker.run.clone()),
        subagent_cap: worker.subagent_cap(home, &wt),
        budget: crate::launch::project_config(home, &wt)
            .ok()
            .and_then(|c| c.headless_budget_usd),
        worktree: wt,
        out: out.clone(),
        prompt: extract_prompt(&plan_md),
        exit_file: dir.join("exit.code"),
        bin: crate::launch::agent_bin(worker.agent)?,
        label: "issues from plan".into(),
        extra: worker.model_args(),
    };
    worker.note_started(home);
    crate::headless::main(&run)?;
    let items = match parse_answer(&fs::read_to_string(&out).unwrap_or_default()) {
        Ok(items) => items,
        Err(e) => {
            crate::headless::agent_status(worker.agent, "error", "issues from plan: no valid list");
            return Err(e.context("the extraction did not return a valid issue list"));
        }
    };
    let json = serde_json::to_string_pretty(&items)?;
    write_plan_file(&plan.pdir, "issues.json", &format!("{json}\n"))?;
    collect(home, &plan.meta)?;
    let n = items.len();
    crate::headless::agent_status(
        worker.agent,
        "done",
        &format!("issues from plan: {n} ready"),
    );
    println!(
        "\n\x1b[32m✓ {n} issues ready.\x1b[0m Run kitchn: Plan → issues to choose and create them.\n"
    );
    for i in &items {
        println!("  {}. {}", i.key, i.title);
    }
    notify(
        &format!("kitchn: {n} issues ready"),
        "Run kitchn: Plan → issues to create them",
    );
    Ok(())
}

/// Writes `name` in the plan folder, never through a link.
fn write_plan_file(pdir: &Path, name: &str, text: &str) -> Result<()> {
    crate::plan::own_dir(pdir)?;
    crate::plan::write_own(&pdir.join(name), text)
}

/// A notification, through Rex from this pane; best effort (the pane says
/// the same).
fn notify(title: &str, body: &str) {
    let notice = crate::notify::Notice::new(title, body);
    let _posted = crate::notify::post(&kitchn_core::RexCli::from_env(), None, &notice);
}

/// Claims the plan's creation run: the record is made only if it is not
/// there, so two runs (the palette and the gardener) never both create.
fn reserve(path: &Path, id: &TaskId) -> Result<()> {
    use std::io::Write as _;
    match kitchn_core::private::options()
        .write(true)
        .create_new(true)
        .open(path)
    {
        Ok(mut f) => {
            let json = serde_json::to_string_pretty(&Record::default())?;
            f.write_all(format!("{json}\n").as_bytes())
                .with_context(|| format!("writing {}", path.display()))
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            let done: Record = fs::read_to_string(path)
                .ok()
                .and_then(|t| serde_json::from_str(&t).ok())
                .unwrap_or_default();
            let list: Vec<String> = done
                .issues
                .iter()
                .map(|c| format!("#{}", c.number))
                .collect();
            bail!(
                "issues for {id} were already created or are being created ({}); see {}",
                if list.is_empty() {
                    "none recorded yet".to_owned()
                } else {
                    list.join(" ")
                },
                path.display()
            )
        }
        Err(e) => Err(e).with_context(|| format!("creating {}", path.display())),
    }
}

/// Records the issue `number` just created, before anything prints it. It
/// exists on the host whatever happens here, so a failure names it.
fn save_created(path: &Path, record: &Record, number: u64, url: &str) -> Result<()> {
    save_record(path, record)
        .with_context(|| format!("created #{number} ({url}), but it is not recorded"))
}

fn save_record(path: &Path, record: &Record) -> Result<()> {
    let json = serde_json::to_string_pretty(record)?;
    kitchn_core::private::write(path, format!("{json}\n"))
        .with_context(|| format!("writing {}", path.display()))
}

/// Creates the issues the owner approved, then the tracking issue, then
/// (on GitHub) the sub-issue and blocked-by links: only from the plan's own
/// gardener, and only once the owner answered "do all of it" to them, in
/// this run of the plan. Each issue is recorded, then printed, and the rest
/// are created whoever reads that.
fn create(home: &Home, plan: &Plan) -> Result<()> {
    if !is_gardener(home, plan)? {
        bail!(
            "only {}'s gardener creates its issues, from its tab, once the owner answered \"do all of it\" on the board",
            plan.meta.id
        );
    }
    // Asked from its own running pane.
    if let Some(why) = plan.not_askable(true) {
        bail!("{why}");
    }
    let items = plan.issues()?;
    let only = requested_keys(home, plan)?;
    let picked = select(&items, Some(&only))?;
    crate::account::use_root(home, &plan.meta.root)?;
    let host = CodeHost::from_repo(&plan.meta.repo, crate::account::gh_program());
    let github = match host {
        CodeHost::GitHub { .. } => true,
        CodeHost::GitLab { .. } | CodeHost::Azure(_) => false,
        CodeHost::Local { .. } => bail!(
            "{} has no code host: there is nowhere to create issues",
            plan.meta.repo
        ),
    };
    // Read once, before anything outward: no write without it.
    let (_, payload) = changes(plan, &picked, github);
    crate::approval::consume(home, &plan.meta, &destination(home, plan), &payload)?;

    let record_path = plan.tdir.join(CREATED);
    reserve(&record_path, &plan.meta.id)?;
    crate::pipe::outlive_reader();
    let mut record = Record::default();
    for item in picked {
        let body = issue_body(item, &record.issues);
        let (number, url) = host
            .create_issue(&item.title, &body, &item.labels)
            .with_context(|| {
                let so_far: Vec<String> = record
                    .issues
                    .iter()
                    .map(|c| format!("#{}", c.number))
                    .collect();
                format!(
                    "stopped at plan item {} (kept in {}); created so far: {}",
                    item.key,
                    record_path.display(),
                    if so_far.is_empty() {
                        "none".into()
                    } else {
                        so_far.join(" ")
                    }
                )
            })?;
        record.issues.push(Created {
            key: item.key.clone(),
            title: item.title.clone(),
            number,
            url: url.clone(),
            depends_on: item.depends_on.clone(),
        });
        save_created(&record_path, &record, number, &url)?;
        println!("{number}\t{url}\t{}", item.title);
    }

    let goal = plan.meta.extra_str("goal").unwrap_or_default();
    let title = tracking_title(&goal);
    let (tracking, tracking_url) =
        create_tracking(&host, &title, &tracking_body(&goal, &record.issues))?;
    record.tracking = Some(tracking_url.clone());
    save_created(&record_path, &record, tracking, &tracking_url)?;
    println!("{tracking}\t{tracking_url}\t{title}");

    if let CodeHost::GitHub { slug, .. } = &host {
        record.unlinked = link_github(&host, slug, tracking, &record.issues);
        save_record(&record_path, &record)?;
    }
    write_plan_file(&plan.pdir, "outcome.md", &outcome(&record))?;
    collect(home, &plan.meta)?;
    // The work queue reads the links: it refreshes only once they all exist.
    links_complete(&record, tracking)?;
    if let CodeHost::GitHub { .. } = host {
        crate::launch::spawn_detached(
            Path::new(&kitchn_exe()),
            &[
                "next",
                "-C",
                &plan.meta.root.display().to_string(),
                "--json",
            ],
        );
    }
    say(&format!(
        "Created {} issues and tracking issue #{tracking}",
        record.issues.len()
    ));
    Ok(())
}

/// Creates the tracking issue. A failure may come after the host made it, so
/// the error never says it was not created.
fn create_tracking(host: &CodeHost, title: &str, body: &str) -> Result<(u64, String)> {
    host.create_issue(title, body, &[]).context(
        "could not confirm whether the tracking issue was created; check the host before retrying",
    )
}

/// Fails, naming what exists, when the code host refused some links: the
/// issues are created, but the queue would read them without their blockers.
///
/// # Errors
/// When any link was refused.
pub fn links_complete(record: &Record, tracking: u64) -> Result<()> {
    if record.unlinked.is_empty() {
        return Ok(());
    }
    let created: Vec<String> = record
        .issues
        .iter()
        .map(|c| format!("#{}", c.number))
        .collect();
    bail!(
        "partly done: created {} and tracking issue #{tracking}, but {} link(s) were refused: {}. \
         Add them by hand on the code host; kitchn next was not refreshed",
        created.join(" "),
        record.unlinked.len(),
        record.unlinked.join("; ")
    )
}

/// GitHub's REST id of an issue, which the link APIs take.
fn github_id(host: &CodeHost, slug: &str, number: u64) -> Option<String> {
    host.gh_api(&[&format!("repos/{slug}/issues/{number}"), "--jq", ".id"])
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

/// Makes each issue a sub-issue of the tracking issue and records "blocked
/// by" between them; returns the links the host refused (kept in the record
/// and the outcome). The bodies keep "Depends on" either way.
fn link_github(host: &CodeHost, slug: &str, parent: u64, created: &[Created]) -> Vec<String> {
    let mut failed = Vec::new();
    for c in created {
        let Some(id) = github_id(host, slug, c.number) else {
            failed.push(format!("#{} (could not read it)", c.number));
            continue;
        };
        let sub = format!("sub_issue_id={id}");
        if host
            .gh_api_write(&[
                "-X",
                "POST",
                &format!("repos/{slug}/issues/{parent}/sub_issues"),
                "-F",
                &sub,
            ])
            .is_err()
        {
            failed.push(format!("#{} as a sub-issue of #{parent}", c.number));
        }
        for d in &c.depends_on {
            let Some(dep) = created.iter().find(|x| &x.key == d) else {
                continue;
            };
            let linked = github_id(host, slug, dep.number).is_some_and(|dep_id| {
                host.gh_api_write(&[
                    "-X",
                    "POST",
                    &format!("repos/{slug}/issues/{}/dependencies/blocked_by", c.number),
                    "-F",
                    &format!("issue_id={dep_id}"),
                ])
                .is_ok()
            });
            if !linked {
                failed.push(format!("#{} blocked by #{}", c.number, dep.number));
            }
        }
    }
    for f in &failed {
        eprintln!("kitchn: link not made: {f}");
    }
    failed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_created_issue_that_cannot_be_recorded_is_named() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let path = tmp.path().join(CREATED);
        let url = "https://github.com/acme/shop/issues/7";
        assert!(save_created(&path, &Record::default(), 7, url).is_ok());
        assert!(path.is_file());
        // A folder stands where the record goes.
        let taken = tmp.path().join("taken");
        fs::create_dir(&taken).unwrap_or_else(|e| unreachable!("{e}"));
        let failed = save_created(&taken, &Record::default(), 7, url)
            .err()
            .map(|e| e.to_string());
        assert_eq!(
            failed,
            Some(format!("created #7 ({url}), but it is not recorded"))
        );
    }

    const PLAN: &str = r#"[
      {"key": "1", "title": "Add the export model", "body": "Scope: model.", "labels": ["export"]},
      {"key": "2", "title": "Export page", "body": "Scope: page.\n", "depends_on": ["1"]},
      {"key": "3", "title": "Docs", "depends_on": ["1", "2"]}
    ]"#;

    fn plan() -> Vec<Planned> {
        parse_issues(PLAN).unwrap_or_else(|e| unreachable!("{e}"))
    }

    fn made(key: &str, number: u64, deps: &[&str]) -> Created {
        Created {
            key: key.into(),
            title: format!("item {key}"),
            number,
            url: format!("https://github.com/acme/app/issues/{number}"),
            depends_on: deps.iter().map(|d| (*d).to_owned()).collect(),
        }
    }

    fn a_plan_task() -> Plan {
        let meta: TaskMeta = serde_json::from_value(serde_json::json!({
            "id": "app-plan-export", "role": "gardener", "repo": "acme/app", "root": "/r/app",
            "agent": "claude", "goal": "Export reports as CSV\nfrom the admin page, see https://example.com/spec"
        }))
        .unwrap_or_else(|e| unreachable!("{e}"));
        Plan {
            meta,
            tdir: "/h/tasks/app-plan-export".into(),
            pdir: "/w/.kr-plan".into(),
        }
    }

    /// Records the open plan `id` with a worktree, settled when `outcome`.
    fn recorded(home: &Home, id: &str, outcome: bool) {
        let wt = home.root().join("wt").join(id);
        let pdir = wt.join(PLAN_DIR);
        fs::create_dir_all(&pdir).unwrap_or_else(|e| unreachable!("{e}"));
        if outcome {
            fs::write(pdir.join("outcome.md"), "Outcome: declined\n")
                .unwrap_or_else(|e| unreachable!("{e}"));
        }
        let meta: TaskMeta = serde_json::from_value(serde_json::json!({
            "id": id, "role": "gardener", "repo": "acme/app", "root": "/r/app",
            "agent": "claude", "worktree": wt, "goal": "Export"
        }))
        .unwrap_or_else(|e| unreachable!("{e}"));
        home.save(&meta).unwrap_or_else(|e| unreachable!("{e}"));
    }

    /// The panes: `app-plan-far`'s server does not answer, `app-plan-shut`'s
    /// is closed, a settled plan's is never asked about, the others run.
    fn panes(meta: &TaskMeta) -> Result<bool> {
        match meta.id.as_str() {
            "app-plan-far" => bail!("cannot tell whether app-plan-far's pane runs"),
            "app-plan-settled" => unreachable!("asked about a settled plan's pane"),
            id => Ok(id != "app-plan-shut"),
        }
    }

    #[test]
    fn a_plan_on_a_silent_server_is_named_beside_those_offered() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        recorded(&home, "app-plan-far", false);
        recorded(&home, "app-plan-near", false);
        recorded(&home, "app-plan-settled", true);
        recorded(&home, "app-plan-shut", false);
        let bad = home.root().join("tasks/app-plan-torn");
        fs::create_dir_all(&bad).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(bad.join("meta.json"), "{ torn").unwrap_or_else(|e| unreachable!("{e}"));
        let got = offered(&home, panes).unwrap_or_else(|e| unreachable!("{e:#}"));
        let ids: Vec<&str> = got.plans.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, ["app-plan-near"]);
        assert_eq!(got.unknown.len(), 2, "{:?}", got.unknown);
        for id in ["app-plan-torn", "app-plan-far"] {
            assert!(
                got.unknown.iter().any(|w| w.contains(id)),
                "{:?}",
                got.unknown
            );
        }
    }

    #[test]
    fn no_plan_is_said_only_when_every_plan_is_known() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let none = |home: &Home| {
            let got = offered(home, panes).unwrap_or_else(|e| unreachable!("{e:#}"));
            got.plans.is_empty() && got.unknown.is_empty()
        };
        assert!(none(&home), "no task at all");
        // A settled plan needs no look at its pane.
        recorded(&home, "app-plan-settled", true);
        recorded(&home, "app-plan-shut", false);
        assert!(none(&home));
        recorded(&home, "app-plan-far", false);
        let Err(e) = offered(&home, panes) else {
            unreachable!("an unknown plan read as none")
        };
        assert!(
            e.to_string().contains("cannot tell whether app-plan-far"),
            "{e:#}"
        );
    }

    #[test]
    fn only_a_running_unsettled_plan_takes_an_approval() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let mut plan = a_plan_task();
        plan.pdir = tmp.path().join("w/.kr-plan");
        plan.tdir = tmp.path().join("h/task");
        // Running, nothing settled: offered.
        assert_eq!(plan.not_askable(true), None);
        // Its pane closed: no answer would reach it.
        assert!(
            plan.not_askable(false)
                .is_some_and(|w| w.contains("gardener is not running"))
        );
        // An outcome, in the worktree or collected: settled.
        for dir in [&plan.pdir, &plan.tdir.join("plan")] {
            fs::create_dir_all(dir).unwrap_or_else(|e| unreachable!("{e}"));
            fs::write(dir.join("outcome.md"), "Outcome: declined\n")
                .unwrap_or_else(|e| unreachable!("{e}"));
            assert!(
                plan.not_askable(true)
                    .is_some_and(|w| w.contains("already has an outcome"))
            );
            fs::remove_file(dir.join("outcome.md")).unwrap_or_else(|e| unreachable!("{e}"));
        }
        // An interrupted creation: settled by the owner, never re-asked.
        fs::create_dir_all(&plan.tdir).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(plan.tdir.join(CREATED), "{}").unwrap_or_else(|e| unreachable!("{e}"));
        assert!(
            plan.not_askable(true)
                .is_some_and(|w| w.contains("creation was interrupted"))
        );
        fs::remove_file(plan.tdir.join(CREATED)).unwrap_or_else(|e| unreachable!("{e}"));
        // Local only: nothing to create, so never offered.
        let repo = std::mem::replace(&mut plan.meta.repo, "local/app".into());
        assert!(
            plan.not_askable(true)
                .is_some_and(|w| w.contains("no code host"))
        );
        plan.meta.repo = repo;
        // Released.
        plan.meta.released_at = Some("2026-12-21T10:00:00Z".into());
        assert!(
            plan.not_askable(true)
                .is_some_and(|w| w.contains("is released"))
        );
    }

    #[test]
    fn the_approval_shows_every_text_the_creation_posts() {
        let items = plan();
        let picked: Vec<&Planned> = items.iter().collect();
        let (lines, payload) = changes(&a_plan_task(), &picked, true);
        assert_eq!(
            lines,
            [
                "create issue #<issue 1> \"Add the export model\" with labels export, with this body:\n\nScope: model.",
                "create issue #<issue 2> \"Export page\", with this body:\n\nScope: page.\n\nDepends on: #<issue 1>\n",
                "create issue #<issue 3> \"Docs\", with this body:\n\nDepends on: #<issue 1>, #<issue 2>\n",
                "create the tracking issue \"Plan: Export reports as CSV\", with this body:\n\nExport reports as CSV\nfrom the admin page, see https://example.com/spec\n\n## Issues\n\n- [ ] #<issue 1> Add the export model\n- [ ] #<issue 2> Export page (after #<issue 1>)\n- [ ] #<issue 3> Docs (after #<issue 1>, #<issue 2>)\n",
                "make #<issue 1> a sub-issue of the tracking issue",
                "make #<issue 2> a sub-issue of the tracking issue",
                "mark #<issue 2> as blocked by #<issue 1>",
                "make #<issue 3> a sub-issue of the tracking issue",
                "mark #<issue 3> as blocked by #<issue 1>",
                "mark #<issue 3> as blocked by #<issue 2>",
            ]
        );
        assert_eq!(payload["repo"], "acme/app");
        assert_eq!(payload["issues"].as_array().map(Vec::len), Some(3));
        // The posted bodies are the shown ones, numbers aside.
        let created = [made("1", 11, &[]), made("2", 12, &["1"])];
        assert_eq!(
            issue_body(&items[1], &created),
            "Scope: page.\n\nDepends on: #11\n"
        );
        // Off GitHub there are no links to make.
        let (off, other) = changes(&a_plan_task(), &picked, false);
        assert_eq!(off.len(), 4);
        assert_ne!(payload, other);
    }

    #[test]
    fn an_unselected_dependency_is_shown_as_not_created() {
        let items = plan();
        let only: BTreeSet<String> = ["2".to_owned()].into();
        let picked = select(&items, Some(&only)).unwrap_or_else(|e| unreachable!("{e}"));
        let (lines, payload) = changes(&a_plan_task(), &picked, true);
        assert!(
            lines[0].ends_with("Depends on: plan item 1 (not created)\n"),
            "{lines:?}"
        );
        assert_eq!(
            payload["links"],
            serde_json::json!(["make #<issue 2> a sub-issue of the tracking issue"])
        );
    }

    #[test]
    fn a_smaller_selection_is_another_approval() {
        let items = plan();
        let all: Vec<&Planned> = items.iter().collect();
        let only: BTreeSet<String> = ["1".to_owned()].into();
        let one = select(&items, Some(&only)).unwrap_or_else(|e| unreachable!("{e}"));
        let (_, every) = changes(&a_plan_task(), &all, true);
        let (_, first) = changes(&a_plan_task(), &one, true);
        assert_ne!(every, first);
    }

    #[test]
    fn a_label_a_host_would_split_is_refused_at_parse() {
        let list = |labels: &str| format!(r#"[{{"key":"1","title":"Export","labels":{labels}}}]"#);
        assert!(parse_issues(&list(r#"["bug","help wanted"]"#)).is_ok());
        for bad in [r#"["bug,help wanted"]"#, r#"["a;b"]"#, r#"[" "]"#] {
            let e = parse_issues(&list(bad))
                .err()
                .map(|e| format!("{e:#}"))
                .unwrap_or_default();
            assert!(e.contains("the labels of issue 1"), "{bad}: {e}");
        }
    }

    #[test]
    fn a_plan_list_reads_with_defaults() {
        let items = plan();
        assert_eq!(items.len(), 3);
        assert_eq!(
            items.first().map(|i| i.labels.clone()),
            Some(vec!["export".to_owned()])
        );
        assert_eq!(items.get(2).map(|i| i.body.as_str()), Some(""));
    }

    #[test]
    fn bad_plan_lists_are_refused() {
        for (text, why) in [
            ("[]", "empty"),
            ("{}", "not a list"),
            (r#"[{"key": 1, "title": "t"}]"#, "not a list"),
            (r#"[{"key": "1", "title": " "}]"#, "key and a title"),
            (
                r#"[{"key": "1", "title": "a"}, {"key": "1", "title": "b"}]"#,
                "twice",
            ),
            (
                r#"[{"key": "1", "title": "a", "depends_on": ["2"]}, {"key": "2", "title": "b"}]"#,
                "not an earlier",
            ),
            (
                r#"[{"key": "1", "title": "a", "depends_on": ["1"]}]"#,
                "not an earlier",
            ),
            (r#"[{"key": "1,2", "title": "a"}]"#, "a comma"),
            (r#"[{"key": "1 a", "title": "a"}]"#, "a comma"),
            (r#"[{"key": "1", "title": "a\nb"}]"#, "line break"),
            (r#"[{"key": "1", "title": "a\tb"}]"#, "line break"),
        ] {
            let err = parse_issues(text)
                .err()
                .map(|e| format!("{e:#}"))
                .unwrap_or_default();
            assert!(err.contains(why), "{text}: {err}");
        }
    }

    #[test]
    fn a_fenced_model_answer_reads() {
        let raw = format!("```json\n{PLAN}\n```\n");
        assert_eq!(parse_answer(&raw).ok(), Some(plan()));
        assert!(parse_answer("Here are the issues: none").is_err());
    }

    #[test]
    fn only_picks_in_plan_order_and_refuses_unknown_keys() {
        let items = plan();
        let only = parse_only("3, 1").unwrap_or_else(|e| unreachable!("{e}"));
        let keys: Vec<&str> = select(&items, Some(&only))
            .unwrap_or_else(|e| unreachable!("{e}"))
            .iter()
            .map(|i| i.key.as_str())
            .collect();
        assert_eq!(keys, ["1", "3"]);
        assert_eq!(select(&items, None).map(|v| v.len()).ok(), Some(3));
        let unknown = parse_only("1,9").unwrap_or_else(|e| unreachable!("{e}"));
        assert!(select(&items, Some(&unknown)).is_err());
        assert!(parse_only(" , ").is_err());
    }

    #[test]
    fn bodies_name_created_dependencies_and_missing_ones() {
        let items = plan();
        let first = items.first().unwrap_or_else(|| unreachable!());
        assert_eq!(issue_body(first, &[]), "Scope: model.");
        let second = items.get(1).unwrap_or_else(|| unreachable!());
        assert_eq!(
            issue_body(second, &[made("1", 41, &[])]),
            "Scope: page.\n\nDepends on: #41\n"
        );
        let third = items.get(2).unwrap_or_else(|| unreachable!());
        assert_eq!(
            issue_body(third, &[made("1", 41, &[])]),
            "Depends on: #41, plan item 2 (not created)\n"
        );
    }

    #[test]
    fn the_tracking_issue_lists_a_checklist() {
        let created = [made("1", 41, &[]), made("2", 42, &["1"])];
        assert_eq!(
            tracking_body("Export to CSV\n", &created),
            "Export to CSV\n\n## Issues\n\n- [ ] #41 item 1\n- [ ] #42 item 2 (after #41)\n"
        );
        assert_eq!(
            tracking_title("Export to CSV https://acme.example/spec  now\nmore"),
            "Plan: Export to CSV now"
        );
        assert_eq!(tracking_title(&"x".repeat(100)).chars().count(), 76);
        assert_eq!(tracking_title(""), "Plan: ");
    }

    #[test]
    fn the_record_round_trips_and_the_outcome_lists_it() {
        let record = Record {
            issues: vec![made("1", 41, &[])],
            tracking: Some("https://github.com/acme/app/issues/43".into()),
            unlinked: Vec::new(),
        };
        let json = serde_json::to_string(&record).unwrap_or_default();
        assert_eq!(
            serde_json::from_str::<Record>(&json).ok(),
            Some(record.clone())
        );
        assert_eq!(
            outcome(&record),
            "Outcome: approved; issues created by kitchn plan issues.\n\n- #41 item 1\n- Tracking: https://github.com/acme/app/issues/43\n"
        );
        let unlinked = Record {
            unlinked: vec!["#41 blocked by #40".into()],
            ..record.clone()
        };
        assert!(outcome(&unlinked).ends_with("- Links not made: #41 blocked by #40\n"));
        let partial: Record = serde_json::from_str(r#"{"issues": []}"#).unwrap_or_default();
        assert_eq!(partial.tracking, None);
    }

    #[test]
    fn only_one_run_reserves_the_record() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let path = tmp.path().join("issues-created.json");
        let id = TaskId::new("app-plan-x").unwrap_or_else(|e| unreachable!("{e}"));
        reserve(&path, &id).unwrap_or_else(|e| unreachable!("{e}"));
        let empty = fs::read_to_string(&path).unwrap_or_default();
        assert_eq!(
            serde_json::from_str::<Record>(&empty).ok(),
            Some(Record::default())
        );
        let err = reserve(&path, &id)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(err.contains("none recorded yet"), "{err}");
        let one = Record {
            issues: vec![made("1", 41, &[])],
            ..Record::default()
        };
        save_record(&path, &one).unwrap_or_else(|e| unreachable!("{e}"));
        let err = reserve(&path, &id)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(err.contains("(#41)"), "{err}");
        assert!(reserve(&tmp.path().join("no/such/dir/x.json"), &id).is_err());
    }

    #[test]
    fn plan_files_are_written_in_the_plan_folder_but_never_through_links() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let pdir = tmp.path().join(".kr-plan");
        write_plan_file(&pdir, "issues.json", "[]\n").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            fs::read_to_string(pdir.join("issues.json")).ok().as_deref(),
            Some("[]\n")
        );
        let victim = tmp.path().join("victim");
        fs::write(&victim, "keep").unwrap_or_else(|e| unreachable!("{e}"));
        std::os::unix::fs::symlink(&victim, pdir.join("outcome.md"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(write_plan_file(&pdir, "outcome.md", "x").is_err());
        assert_eq!(fs::read_to_string(&victim).ok().as_deref(), Some("keep"));
        let linked = tmp.path().join("linked-plan");
        std::os::unix::fs::symlink(tmp.path(), &linked).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(write_plan_file(&linked, "issues.json", "[]").is_err());
    }

    /// Links go to github.com, where `create_issue` made the issues, even
    /// when `GH_HOST` names another host.
    #[cfg(unix)]
    #[test]
    fn links_name_the_host_the_issues_were_created_on() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (gh, log) = crate::code_host::fake_gh_elsewhere(tmp.path());
        let host = CodeHost::GitHub {
            slug: "acme/app".into(),
            gh: gh.into(),
        };
        let failed = link_github(
            &host,
            "acme/app",
            9,
            &[made("1", 1, &[]), made("2", 2, &["1"])],
        );
        assert!(failed.is_empty(), "{failed:?}");
        let calls = fs::read_to_string(&log).unwrap_or_default();
        // Per issue: its id and its sub-issue link; then the dependency's id
        // and the blocked-by link.
        assert_eq!(calls.lines().count(), 6, "{calls}");
        for call in calls.lines() {
            assert!(
                call.starts_with("github.com api --hostname github.com "),
                "{call}"
            );
        }
        assert!(calls.contains("repos/acme/app/issues/9/sub_issues"));
        assert!(calls.contains("repos/acme/app/issues/2/dependencies/blocked_by"));
    }

    /// The fake gh answers `77`, which names no issue: the issue may still
    /// exist, so the error must not say it was not created.
    #[cfg(unix)]
    #[test]
    fn an_unreadable_tracking_answer_is_reported_as_unconfirmed() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (gh, _) = crate::code_host::fake_gh_elsewhere(tmp.path());
        let host = CodeHost::GitHub {
            slug: "acme/app".into(),
            gh: gh.into(),
        };
        let err = create_tracking(&host, "Plan: export", "- [ ] #1")
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert_eq!(
            err,
            "could not confirm whether the tracking issue was created; check the host before retrying"
        );
        assert!(create_tracking(&CodeHost::from_repo("local/n", "gh"), "t", "b").is_err());
    }

    #[test]
    fn refused_links_fail_the_run_and_name_what_exists() {
        let mut record = Record {
            issues: vec![made("1", 41, &[]), made("2", 42, &["1"])],
            tracking: Some("https://github.com/acme/app/issues/43".into()),
            unlinked: Vec::new(),
        };
        assert!(links_complete(&record, 43).is_ok());
        record.unlinked = vec!["#42 blocked by #41".into()];
        let err = links_complete(&record, 43)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(
            err.starts_with("partly done: created #41 #42 and tracking issue #43, but 1 link(s) were refused: #42 blocked by #41"),
            "{err}"
        );
    }

    #[test]
    fn only_the_current_worktree_list_is_used() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (current, collected) = (tmp.path().join("wt.json"), tmp.path().join("copy.json"));
        let id = TaskId::new("app-plan-x").unwrap_or_else(|e| unreachable!("{e}"));
        let read = || current_list(&current, &collected, &id).map_err(|e| e.to_string());
        // Withdrawn from the worktree, still in the collected copy: refused.
        fs::write(&collected, PLAN).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(read().err().unwrap_or_default().contains("no issues.json"));
        // The same list in both: read.
        fs::write(&current, PLAN).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(read().ok(), Some(plan()));
        // Revised since it was collected: refused.
        fs::write(&current, r#"[{"key": "1", "title": "Other"}]"#)
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(read().err().unwrap_or_default().contains("differs"));
        // A link in the worktree: refused.
        fs::remove_file(&current).unwrap_or_else(|e| unreachable!("{e}"));
        std::os::unix::fs::symlink(&collected, &current).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(read().err().unwrap_or_default().contains("is a link"));
    }

    #[test]
    fn the_extract_prompt_holds_the_plan() {
        let p = extract_prompt("# Plan\n1. Export");
        assert!(p.contains("<plan>\n# Plan\n1. Export\n</plan>"));
        assert!(p.contains("Output only the JSON."));
    }
}
