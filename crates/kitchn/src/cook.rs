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
use crate::repo::{MAX_SUFFIX, Repo, attempts, cook_worktree, exclude_add, run, slugify};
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
            Some(path) => {
                fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?
            }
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
            Some(path) => {
                fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?
            }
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
        body: &str,
        base: Option<String>,
    ) -> Result<(String, Option<StackInfo>)> {
        match self {
            Self::Issue(n) => choose_base(repo, home, *n, body, base),
            Self::Written(_) => Ok((base.unwrap_or_else(|| repo.default_base()), None)),
        }
    }

    /// Its tab's title: `cook #12`, `cook: apply the HAS`.
    #[must_use]
    pub fn tab(&self) -> String {
        match self {
            Self::Issue(n) => format!("cook #{n}"),
            Self::Written(text) => {
                format!(
                    "cook: {}",
                    text.split_whitespace()
                        .take(4)
                        .collect::<Vec<_>>()
                        .join(" ")
                )
            }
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

/// A new cook's key: `key` when no task holds it; else, while every task
/// holding it or one of its suffixes is settled (done, failed or released),
/// the first suffix (`-2`, `-3`, …) that no task holds and `in_use` does not
/// refuse (its worktree or branch is there). Any attempt still working,
/// blocked or starting refuses the brief, as before; so does a record that
/// cannot be read. Returns the suffix: empty for `key` itself.
fn fresh_suffix(
    home: &Home,
    rex: &impl Rex,
    name: &str,
    key: &str,
    in_use: impl Fn(&str) -> bool,
) -> Result<String> {
    let mut free = None;
    for (suffix, id) in attempts(name, key)? {
        match home.load(&id) {
            Ok(m) => refuse_live(home, rex, &m)?,
            Err(kitchn_core::Error::NoTask(_)) => {
                if free.is_none() && (suffix.is_empty() || !in_use(&suffix)) {
                    free = Some(suffix);
                }
            }
            Err(e) => return Err(e).with_context(|| format!("reading task {id}")),
        }
    }
    free.with_context(|| {
        format!(
            "task {name}-{key} and its suffixes up to -{MAX_SUFFIX} are taken; dishwash some first"
        )
    })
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
            host: repo.host.kind().to_owned(),
            skills: Config::load(home)
                .map(|c| c.for_project(&repo.project).skills)
                .unwrap_or_default(),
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
    let stacked = stack.map_or_else(String::new, |s| format!(", stacked on #{}", s.issue));
    let tab = args.order.tab();
    say(&format!(
        "{tab} started with {agent}{stacked}: tab \"{tab}\" in {}",
        repo.name
    ));
}

/// The key, id and branch of a new cook for `order`: its own, or the next
/// free suffix's when settled tasks hold it (see [`fresh_suffix`]).
fn new_task(
    home: &Home,
    rex: &impl Rex,
    repo: &Repo,
    order: &Order,
    config: &Config,
    title: &str,
) -> Result<(String, TaskId, String)> {
    let branch_of =
        |suffix: &str| format!("{}{}{suffix}", config.branch_prefix, slugify(title, 32));
    let base_key = order.key();
    let worktrees = home.root().join("worktrees").join(&repo.name);
    // Origin's branches as last fetched (run_cook fetches first).
    let suffix = fresh_suffix(home, rex, &repo.name, &base_key, |suffix| {
        let branch = branch_of(suffix);
        worktrees.join(format!("{base_key}{suffix}")).exists()
            || ["refs/heads", "refs/remotes/origin"].iter().any(|refs| {
                repo.git_ok(&["show-ref", "-q", "--verify", &format!("{refs}/{branch}")])
            })
    })?;
    let key = format!("{base_key}{suffix}");
    let id = TaskId::new(&format!("{}-{key}", repo.name))?;
    let branch = branch_of(&suffix);
    if !suffix.is_empty() {
        eprintln!(
            "kitchn: {}-{base_key} is settled; cooking this as {id} on branch {branch}",
            repo.name
        );
    }
    Ok((key, id, branch))
}

/// `kitchn cook`.
pub fn run_cook(args: &CookArgs<'_>) -> Result<()> {
    let home = Home::from_env()?;
    let rex = RexCli::from_env();
    let repo = Repo::resolve(args.dir)?;
    let issue = args.order.issue(&repo)?;
    let config = Config::load(&home)?.for_project(&repo.project);
    let (station_agent, station_model) = config.station(kitchn_core::Post::Cook);
    let agent = args.agent.or(station_agent).unwrap_or(Agent::Claude);
    let model = args.model.clone().or(station_model);
    if repo.has_origin() {
        repo.git(&["fetch", "-q", "origin"])?;
    }
    let (key, id, branch) = new_task(&home, &rex, &repo, &args.order, &config, &issue.title)?;
    let (base, stack) = args
        .order
        .base(&repo, &home, &issue.body, args.base.clone())?;
    ensure_new_branch(&repo, &branch)?;

    let wt = home.root().join("worktrees").join(&repo.name).join(&key);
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
        title: args.order.tab(),
        cwd: &wt,
        task_id: id.as_str(),
        agent,
        args: model
            .iter()
            .flat_map(|m| ["--model".to_owned(), m.clone()])
            .collect(),
        prompt: brief,
        place: repo_place(&rex, &repo.project)?,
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
    let meta = TaskMeta {
        id: id.clone(),
        role: Role::Cook,
        repo: repo.slug.clone(),
        root: repo.root.clone(),
        worktree: Some(wt.clone()),
        agent,
        window: Some(pane.window),
        block: Some(pane.block.clone()),
        issue: match args.order {
            Order::Issue(n) => Some(n),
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
    crate::launch::save_locked(&home, &meta)?;
    crate::activity::note(
        &home,
        &meta,
        kitchn_core::ActivityKind::Event,
        &format!(
            "started with {agent}{} on {}",
            model
                .as_deref()
                .map_or_else(String::new, |m| format!(" ({m})")),
            meta.branch.as_deref().unwrap_or("?")
        ),
    );
    println!("{id}\t{}\t{}", pane.block, wt.display());

    after_start(&repo, args, agent, stack.as_ref());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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

    fn suffix(home: &Home, in_use: impl Fn(&str) -> bool) -> std::result::Result<String, String> {
        fresh_suffix(home, &Idle, "shop", "fix-login", in_use).map_err(|e| e.to_string())
    }

    #[test]
    fn a_free_key_is_kept() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        assert_eq!(suffix(&home, |_| false), Ok(String::new()));
    }

    #[test]
    fn a_settled_key_gets_the_next_free_suffix() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        save(&home, "fix-login", true, false);
        assert_eq!(suffix(&home, |_| false), Ok("-2".into()));
        // -2 released, -3's branch or worktree still there: -4.
        save(&home, "fix-login-2", false, true);
        assert_eq!(suffix(&home, |s| s == "-3"), Ok("-4".into()));
        // A released task under the key itself counts as settled too.
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        save(&home, "fix-login", false, true);
        assert_eq!(suffix(&home, |_| false), Ok("-2".into()));
    }

    #[test]
    fn a_working_task_still_refuses_its_key() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        save(&home, "fix-login", false, false);
        assert_eq!(
            suffix(&home, |_| false),
            Err("task shop-fix-login is already open (working); dishwash it first".into())
        );
        // Settled itself, but its -2 still working: refused on -2.
        save(&home, "fix-login", true, false);
        save(&home, "fix-login-2", false, false);
        assert_eq!(
            suffix(&home, |_| false),
            Err("task shop-fix-login-2 is already open (working); dishwash it first".into())
        );
    }

    #[test]
    fn a_live_later_attempt_refuses_even_with_an_earlier_gap() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        save(&home, "fix-login", true, false);
        // -2 was skipped (its branch was there then); -3 is working.
        save(&home, "fix-login-3", false, false);
        assert_eq!(
            suffix(&home, |_| false),
            Err("task shop-fix-login-3 is already open (working); dishwash it first".into())
        );
    }

    #[test]
    fn an_unreadable_attempt_is_an_error_not_a_free_id() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        save(&home, "fix-login", true, false);
        let id = TaskId::new("shop-fix-login-2").unwrap_or_else(|e| unreachable!("{e}"));
        fs::create_dir_all(home.task_dir(&id)).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(home.task_dir(&id).join("meta.json"), "{\"id\":")
            .unwrap_or_else(|e| unreachable!("{e}"));
        let err = suffix(&home, |_| false).err().unwrap_or_default();
        assert!(err.starts_with("reading task shop-fix-login-2"), "{err}");
    }

    #[test]
    fn the_suffixes_run_out() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        save(&home, "fix-login", true, false);
        assert_eq!(
            suffix(&home, |_| true),
            Err(
                "task shop-fix-login and its suffixes up to -99 are taken; dishwash some first"
                    .into()
            )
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
}
