//! `kitchn fix`: a fresh agent takes over a cook's branch for one round of
//! fixes, from inspections, a pull request review, its open threads, or a
//! note from the owner.

use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail};
use kitchn_core::{
    Agent, Briefs, COOK_REPORT, Finding, FixBrief, Home, RexCli, Role, TaskId, TaskMeta, TaskState,
    collect, demote_headings, output_path, state_of,
};

use crate::launch::{Interactive, kitchn_exe, repo_place, spawn_detached};

use crate::util::{now_utc, say};
use serde::Deserialize;

/// Rounds allowed before the owner must question the premise (`--again`).
const MAX_ROUNDS: u32 = 2;

/// The cook's mark after `kitchn fix --again`: it no longer starts its own
/// inspections; the sous-chef does.
pub const INSPECT_BY_HAND: &str = "inspect_by_hand";
/// When the cook's current fix round started.
pub const ROUND_STARTED_AT: &str = "round_started_at";

/// The options of `kitchn fix`.
pub struct FixArgs {
    /// The cook's task id.
    pub id: String,
    /// The fixing agent (default: the cook's).
    pub agent: Option<Agent>,
    /// Tasks whose output holds the findings (default: the latest inspection
    /// and the latest review of the branch's open pull request).
    pub from: Vec<String>,
    /// Add the pull request's unresolved review threads.
    pub pr_threads: bool,
    /// A note from the owner.
    pub note: Option<String>,
    /// Allow a round past [`MAX_ROUNDS`].
    pub again: bool,
}

/// Whether the cook's inspections are the sous-chef's to start: it had a
/// round past the limit (`kitchn fix --again`).
pub fn inspects_by_hand(cook: &TaskMeta) -> bool {
    cook.extra.get(INSPECT_BY_HAND) == Some(&serde_json::Value::Bool(true))
}

/// The open pull or merge request whose source is `branch`.
fn open_pr(home: &Home, meta: &TaskMeta, branch: &str) -> Option<u64> {
    crate::ci::host_for(home, meta).change_for_branch(branch, false)
}

/// The latest inspection of the cook with a saved result.
fn latest_inspection(home: &Home, id: &TaskId) -> Option<TaskMeta> {
    (1..=999)
        .map_while(|n| {
            let t = TaskId::new(&format!("{id}-inspect-{n}")).ok()?;
            home.load(&t).ok()
        })
        .last()
}

/// The latest review (expediter) of this pull request, released or not.
fn latest_review(home: &Home, slug: &str, pr: u64) -> Option<TaskMeta> {
    home.task_ids()
        .ok()?
        .iter()
        .filter_map(|t| home.load(t).ok())
        .filter(|m| m.role == Role::Expediter && m.repo == slug && m.pr == Some(pr))
        .max_by(|a, b| a.created_at.cmp(&b.created_at))
}

#[derive(Debug, Deserialize)]
struct Author {
    login: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Comment {
    author: Option<Author>,
    body: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Thread {
    is_resolved: bool,
    path: String,
    line: Option<u64>,
    comments: Nodes<Comment>,
}

#[derive(Debug, Deserialize)]
struct Nodes<T> {
    nodes: Vec<T>,
}

/// Unresolved threads as Markdown: a heading per `path:line`, a line per comment.
fn threads_markdown(threads: &[Thread]) -> String {
    threads
        .iter()
        .filter(|t| !t.is_resolved)
        .map(|t| {
            let line = t.line.map_or_else(|| "?".to_owned(), |l| l.to_string());
            let comments: Vec<String> = t
                .comments
                .nodes
                .iter()
                .map(|c| {
                    let who = c
                        .author
                        .as_ref()
                        .and_then(|a| a.login.as_deref())
                        .unwrap_or("?");
                    format!("- {who}: {}", c.body)
                })
                .collect();
            format!("### {}:{line}\n{}\n", t.path, comments.join("\n"))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Unresolved review threads of a GitHub pull request, as Markdown.
pub fn github_threads(host: &crate::code_host::CodeHost, slug: &str, pr: u64) -> Result<String> {
    let (o, n) = slug.split_once('/').context("odd repository name")?;
    let query = "query($o:String!,$n:String!,$p:Int!){repository(owner:$o,name:$n){pullRequest(number:$p){
        reviewThreads(first:100){nodes{isResolved path line comments(first:20){nodes{author{login} body}}}}}}}";
    let json = host.gh_run(&[
        "api",
        "graphql",
        "-f",
        &format!("o={o}"),
        "-f",
        &format!("n={n}"),
        "-F",
        &format!("p={pr}"),
        "-f",
        &format!("query={query}"),
        "--jq",
        ".data.repository.pullRequest.reviewThreads.nodes",
    ])?;
    let threads: Vec<Thread> = serde_json::from_str(&json).context("reading the review threads")?;
    Ok(threads_markdown(&threads))
}

fn has_output(home: &Home, m: &TaskMeta) -> bool {
    fs::read_to_string(output_path(home, m)).is_ok_and(|t| !t.trim().is_empty())
}

/// The findings for a round: the tasks to read, review threads, the note.
fn gather(
    home: &Home,
    args: &FixArgs,
    meta: &TaskMeta,
    id: &TaskId,
    branch: &str,
    pr: Option<u64>,
) -> Result<(Vec<TaskMeta>, String, String)> {
    let mut sources: Vec<TaskMeta> = Vec::new();
    if args.from.is_empty() {
        sources.extend(latest_inspection(home, id).filter(|m| has_output(home, m)));
        if let Some(p) = pr {
            sources.extend(latest_review(home, &meta.repo, p).filter(|m| has_output(home, m)));
        }
    } else {
        for f in &args.from {
            let m = home.load(&TaskId::new(f)?)?;
            if !has_output(home, &m) {
                bail!("{f} has no output");
            }
            sources.push(m);
        }
    }
    let threads = if args.pr_threads {
        let p = pr.with_context(|| format!("no open PR for {branch}"))?;
        crate::ci::host_for(home, meta).review_threads(p)?
    } else {
        String::new()
    };
    let note = args.note.clone().unwrap_or_default();
    if sources.is_empty() && threads.trim().is_empty() && note.trim().is_empty() {
        bail!("no findings for {id}: inspect it first, or pass --from, --pr-threads or --note");
    }

    Ok((sources, threads, note))
}

/// A fix round: its number, and whether it is past the limit (`--again`).
#[derive(Debug, Clone, Copy)]
struct Round {
    n: u32,
    again: bool,
}

/// Closes the cook's last pane and opens the fixing agent in a new tab.
fn relaunch(
    home: &Home,
    rex: &RexCli,
    meta: &TaskMeta,
    wt: &Path,
    agent: Agent,
    Round { n: round, again }: Round,
    brief: String,
) -> Result<TaskMeta> {
    let (station_agent, station_model) =
        crate::launch::station(home, &meta.root, kitchn_core::Post::Cook)?;
    // The station's model fits only the station's agent.
    let model = station_model.filter(|_| station_agent.is_none_or(|a| a == agent));
    // The house lock from closing the old tab to saving the new one, so a
    // dishwash never judges the old pane while the new agent starts.
    let lock = home.lock()?;
    if !home.load(&meta.id)?.is_open() {
        bail!("{} was released", meta.id);
    }
    if !wt.is_dir() {
        bail!("its worktree is gone: {}", wt.display());
    }
    // Retire the previous agent's tab: its turn is over and one writer is allowed.
    if let Some(b) = &meta.block {
        rex.close_block(b)?;
    }
    let name = crate::workspace::project_of_root(&meta.root);
    let issue = meta.issue.unwrap_or_default();
    let pane = Interactive {
        title: format!("fix #{issue} (round {round})"),
        cwd: wt,
        task_id: meta.id.as_str(),
        agent,
        args: crate::launch::model_args(model),
        prompt: brief,
        place: repo_place(rex, &name)?,
    }
    .open(rex, home)?;
    // The watcher's settled state was the last round's.
    let _ = fs::remove_file(home.task_dir(&meta.id).join(crate::status::OBSERVED));
    // Only the round's fields, over the record as it is now.
    let (meta, ()) = home.update_held(&lock, &meta.id, |meta| {
        meta.window = Some(pane.window);
        meta.block = Some(pane.block.clone());
        meta.agent = agent;
        meta.extra
            .insert("fix_round".into(), round.to_string().into());
        meta.extra.remove("closed_at");
        meta.extra.insert(ROUND_STARTED_AT.into(), now_utc().into());
        if again {
            meta.extra
                .insert(INSPECT_BY_HAND.into(), serde_json::Value::Bool(true));
        }
        // A new round is not done until it says so again.
        meta.done = None;
    })?;
    Ok(meta)
}

/// The findings each source task saved.
fn findings_of(home: &Home, sources: &[TaskMeta]) -> Vec<Finding> {
    sources
        .iter()
        .map(|m| Finding {
            id: m.id.to_string(),
            role: m.role.to_string(),
            agent: m.agent.to_string(),
            text: fs::read_to_string(output_path(home, m)).unwrap_or_default(),
        })
        .collect()
}

/// What a round works from: "2 review(s), PR threads, your note".
fn sources_said(reviews: usize, threads: &str, note: &str) -> String {
    let mut what = format!("{reviews} review(s)");
    if !threads.trim().is_empty() {
        what.push_str(", PR threads");
    }
    if !note.trim().is_empty() {
        what.push_str(", your note");
    }
    what
}

/// `kitchn fix`.
pub fn run_fix(args: &FixArgs) -> Result<()> {
    let home = Home::from_env()?;
    let rex = RexCli::from_env();
    let id = TaskId::new(&args.id)?;
    let meta = home.load(&id)?;
    crate::account::use_root(&home, &meta.root)?;
    if meta.role != Role::Cook {
        bail!("{id} is not a cook");
    }
    if meta.released_at.is_some() {
        bail!("{id} was released");
    }
    let wt = meta
        .worktree
        .clone()
        .filter(|w| w.is_dir())
        .with_context(|| format!("{id}: its worktree is gone"))?;
    let branch = meta.branch.clone().context("the cook has no branch")?;
    let state = state_of(&home, &meta, &rex)?;
    if !matches!(state, TaskState::Done | TaskState::Failed) {
        bail!("{id} is {state}: one writer per branch, so let it finish first");
    }
    let round = meta
        .extra_str("fix_round")
        .and_then(|r| r.parse::<u32>().ok())
        .unwrap_or(0)
        .saturating_add(1);
    if round > MAX_ROUNDS && !args.again {
        bail!(
            "{id} already had {MAX_ROUNDS} fix rounds; question the premise with the owner before another (--again)"
        );
    }
    let agent = args.agent.unwrap_or(meta.agent);

    let pr = open_pr(&home, &meta, &branch);
    let (sources, threads, note) = gather(&home, args, &meta, &id, &branch, pr)?;

    // Keep the previous report; the new agent writes a fresh one.
    let meta = collect(&home, &meta)?;
    let tdir = home.task_dir(&id);
    let report = tdir.join("report.md");
    let previous_path = tdir.join(format!("report-round{}.md", round - 1));
    if fs::metadata(&report).is_ok_and(|m| m.len() > 0) {
        fs::rename(&report, &previous_path).context("keeping the previous report")?;
    }
    let _ = fs::remove_file(wt.join(COOK_REPORT));

    let findings = findings_of(&home, &sources);
    let brief = Briefs::new()?.render(
        "fix.md",
        &FixBrief {
            round,
            slug: meta.repo.clone(),
            issue: meta.issue,
            worktree: wt.display().to_string(),
            branch,
            task_id: id.to_string(),
            kitchn: kitchn_exe(),
            report_name: COOK_REPORT.into(),
            original: demote_headings(&kitchn_core::without_memory(
                &fs::read_to_string(tdir.join("brief.md")).unwrap_or_default(),
            )),
            previous: fs::read_to_string(&previous_path).unwrap_or_default(),
            findings: findings.clone(),
            pr,
            threads: threads.trim().to_owned(),
            note: note.trim().to_owned(),
            inspect_by_hand: args.again || inspects_by_hand(&meta),
        },
        &crate::memory::for_brief(&home, &meta.root, kitchn_core::MemoryFile::Cook),
    )?;
    let brief_path = tdir.join(format!("fix-round{round}.md"));
    fs::write(&brief_path, &brief).context("writing the fix brief")?;

    let meta = relaunch(
        &home,
        &rex,
        &meta,
        &wt,
        agent,
        Round {
            n: round,
            again: args.again,
        },
        brief,
    )?;
    let issue = meta.issue.unwrap_or_default();
    spawn_detached(
        Path::new(&kitchn_exe()),
        &["next", "-C", &meta.root.display().to_string(), "--json"],
    );
    let what = sources_said(findings.len(), &threads, &note);
    crate::activity::note(
        &home,
        &meta,
        kitchn_core::ActivityKind::Event,
        &format!("fix round {round} started with {agent} ({what})"),
    );
    say(&format!(
        "Fix round {round} for #{issue} started with {agent} ({what})"
    ));
    let block = meta.block.as_ref().map_or("", |b| b.as_str());
    println!("{id}\t{block}\t{}", brief_path.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn thread(resolved: bool, line: Option<u64>) -> Thread {
        Thread {
            is_resolved: resolved,
            path: "src/a.rs".into(),
            line,
            comments: Nodes {
                nodes: vec![
                    Comment {
                        author: Some(Author {
                            login: Some("dan".into()),
                        }),
                        body: "Rename this.".into(),
                    },
                    Comment {
                        author: None,
                        body: "Agreed.".into(),
                    },
                ],
            },
        }
    }

    #[test]
    fn threads_markdown_lists_open_threads() {
        let md = threads_markdown(&[thread(false, Some(12)), thread(true, Some(3))]);
        assert_eq!(md, "### src/a.rs:12\n- dan: Rename this.\n- ?: Agreed.\n");
    }

    #[test]
    fn threads_without_a_line_show_a_question_mark() {
        assert!(threads_markdown(&[thread(false, None)]).starts_with("### src/a.rs:?"));
    }

    #[test]
    fn no_open_threads_is_empty() {
        assert_eq!(threads_markdown(&[thread(true, Some(1))]), "");
        assert_eq!(threads_markdown(&[]), "");
    }
}
