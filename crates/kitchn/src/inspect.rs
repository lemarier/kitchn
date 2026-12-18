//! `kitchn inspect`: the other agent checks a finished result, read only.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail};
use kitchn_core::{
    Agent, Briefs, Card, Home, InspectBrief, Place, Reader, RexCli, Role, SplitDirection, TaskId,
    TaskMeta, collect, install_standards, output_path, role_card, standards_for,
};

use crate::launch::{Headless, repo_place};

/// The options of `kitchn inspect`.
pub struct InspectArgs<'a> {
    /// The task to inspect.
    pub subject: &'a str,
    /// The inspecting agent (default: the other one).
    pub agent: Option<Agent>,
    /// `--model` for the agent.
    pub model: Option<String>,
}

/// The first free `<subject>-inspect-<n>` (at most 999 inspections).
fn next_id(home: &Home, subject: &TaskId) -> Result<TaskId> {
    for n in 1..=999 {
        let id = TaskId::new(&format!("{subject}-inspect-{n}"))?;
        if !home.task_dir(&id).join("meta.json").is_file() {
            return Ok(id);
        }
    }
    bail!("{subject} has 999 inspections already")
}

/// Beside the subject's pane when it is still there, else a new tab.
fn place_for(rex: &RexCli, subject: &TaskMeta) -> Result<Place> {
    if let (Some(block), Some(window)) = (&subject.block, &subject.window)
        && rex.pane_exists(block)?
    {
        return Ok(Place::Split {
            anchor: block.clone(),
            window: window.clone(),
            direction: SplitDirection::Below,
            ratio: 40,
        });
    }
    repo_place(rex, &crate::workspace::project_of_root(&subject.root))
}

/// Refuses a task whose last launch failed, even with a result from an
/// earlier run on disk, and a task with no result yet; else its result.
fn inspectable(subject: &TaskMeta, artifact_path: &Path) -> Result<String> {
    if subject.extra.get(crate::research::LAUNCH_FAILED) == Some(&serde_json::Value::Bool(true)) {
        bail!(
            "{}'s last launch failed: {} is from an earlier run; run it again first",
            subject.id,
            artifact_path.display()
        );
    }
    let artifact = fs::read_to_string(artifact_path).unwrap_or_default();
    if artifact.trim().is_empty() {
        bail!(
            "{} has no result yet ({})",
            subject.id,
            artifact_path.display()
        );
    }
    Ok(artifact)
}

/// Saves the inspection's first record under the house lock, which
/// `dishwash --confirm` holds for its whole pass: once saved, dishwash sees
/// the inspection uses the worktree; if dishwash removed it first, this
/// refuses.
fn save_in_worktree(home: &Home, meta: &TaskMeta, wt: &Path, subject_id: &TaskId) -> Result<()> {
    let _lock = home.lock()?;
    if !wt.is_dir() {
        bail!("its worktree is gone: {}", wt.display());
    }
    if !home.load(subject_id)?.is_open() {
        bail!("{subject_id} was released");
    }
    home.save(meta)?;
    Ok(())
}

/// `kitchn inspect`.
pub fn run(args: &InspectArgs<'_>) -> Result<()> {
    let home = Home::from_env()?;
    let rex = RexCli::from_env();
    let subject_id = TaskId::new(args.subject)?;
    let subject = collect(&home, &home.load(&subject_id)?)?;
    crate::account::use_root(&home, &subject.root)?;
    let artifact_path = output_path(&home, &subject);
    let artifact = inspectable(&subject, &artifact_path)?;
    let (station_agent, station_model) =
        crate::launch::station(&home, &subject.root, kitchn_core::Post::Inspector)?;
    let agent = args
        .agent
        .or(station_agent)
        .unwrap_or_else(|| subject.agent.other());
    let model = args.model.clone().or(station_model);
    let wt = subject
        .worktree
        .clone()
        .context("the task has no checkout to inspect")?;
    if !wt.is_dir() {
        bail!("its worktree is gone: {}", wt.display());
    }

    let id = next_id(&home, &subject_id)?;
    let tdir = home.task_dir(&id);
    fs::create_dir_all(&tdir).with_context(|| format!("creating {}", tdir.display()))?;
    let standards_dir = install_standards(home.root())?;
    let brief = Briefs::new()?.render(
        "inspect.md",
        &InspectBrief {
            subject: subject_id.to_string(),
            subject_role: subject.role.to_string(),
            subject_agent: subject.agent.to_string(),
            worktree: wt.display().to_string(),
            base: subject.extra_str("base").unwrap_or_default(),
            head: subject.extra_str("head").unwrap_or_default(),
            role_card: role_card(Card::Inspector),
            standards_dir: standards_dir.display().to_string(),
            standards: standards_for(Reader::Reviewer, &wt)
                .into_iter()
                .map(String::from)
                .collect(),
            artifact,
        },
    )?;
    fs::write(tdir.join("brief.md"), &brief).context("writing the brief")?;

    let mut extra = BTreeMap::new();
    extra.insert(
        "requested_by".into(),
        std::env::var("KR_TASK").unwrap_or_default().into(),
    );
    let mut meta = TaskMeta {
        id: id.clone(),
        role: Role::Inspector,
        repo: subject.repo.clone(),
        root: subject.root.clone(),
        worktree: Some(wt.clone()),
        agent,
        window: None,
        block: None,
        issue: None,
        pr: None,
        branch: None,
        subject: Some(subject_id.clone()),
        created_at: Some(crate::util::now_utc()),
        released_at: None,
        done: None,
        extra,
    };
    save_in_worktree(&home, &meta, &wt, &subject_id)?;

    let place = place_for(&rex, &subject)?;
    let out = output_path(&home, &meta);
    let pane = Headless {
        title: format!("inspect ({agent})"),
        cwd: &wt,
        task_id: id.as_str(),
        task_dir: &tdir,
        agent,
        args: crate::launch::model_args(model),
        prompt: brief,
        out: &out,
        place,
    }
    .open(&rex, &home)?;
    meta.window = Some(pane.window);
    meta.block = Some(pane.block.clone());
    crate::launch::save_launched_locked(&home, &meta)?;
    crate::activity::note(
        &home,
        &subject,
        kitchn_core::ActivityKind::Event,
        &format!("inspection {id} started ({agent})"),
    );
    println!("{id}\t{}\t{}", pane.block, out.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn commis(home: &Home, id: &str) -> TaskMeta {
        let meta = TaskMeta {
            id: TaskId::new(id).unwrap_or_else(|e| unreachable!("{e}")),
            role: Role::Commis,
            repo: "acme/app".into(),
            root: "/r/app".into(),
            worktree: Some("/w/app".into()),
            agent: Agent::Claude,
            window: None,
            block: None,
            issue: None,
            pr: None,
            branch: None,
            subject: None,
            created_at: None,
            released_at: None,
            done: None,
            extra: BTreeMap::new(),
        };
        home.save(&meta).unwrap_or_else(|e| unreachable!("{e}"));
        meta
    }

    #[test]
    fn a_saved_result_is_inspectable() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let meta = commis(&home, "app-research-a");
        let out = output_path(&home, &meta);
        fs::write(&out, "Findings.\n").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            inspectable(&meta, &out).ok().as_deref(),
            Some("Findings.\n")
        );
    }

    #[test]
    fn a_missing_or_blank_result_is_refused() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let meta = commis(&home, "app-research-b");
        let out = output_path(&home, &meta);
        assert!(inspectable(&meta, &out).is_err());
        fs::write(&out, " \n").unwrap_or_else(|e| unreachable!("{e}"));
        assert!(inspectable(&meta, &out).is_err());
    }

    /// A rerun whose pane did not open keeps the earlier research.md on disk;
    /// inspect must not take it for the new run's answer.
    #[test]
    fn a_rerun_whose_pane_failed_is_refused_despite_an_earlier_result() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let mut meta = commis(&home, "app-research-c");
        let out = output_path(&home, &meta);
        assert!(out.ends_with("research.md"), "{}", out.display());
        fs::write(&out, "The earlier run's answer.\n").unwrap_or_else(|e| unreachable!("{e}"));
        crate::research::release_unlaunched(&home, &mut meta);
        let saved = home.load(&meta.id).unwrap_or_else(|e| unreachable!("{e}"));
        let err = inspectable(&saved, &out)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(err.contains("last launch failed"), "{err}");
    }
}
