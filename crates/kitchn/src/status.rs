//! `kitchn status`.

use std::io::Write;

use anyhow::{Context, Result};
use kitchn_core::{Home, RexCli, TaskId, TaskMeta, output_path, state_of};

/// Loads the open tasks, or the named ones, with bad records reported on stderr.
pub fn load_tasks(home: &Home, ids: &[String]) -> Result<Vec<TaskMeta>> {
    if ids.is_empty() {
        let (open, bad) = home.open_tasks()?;
        for e in bad {
            eprintln!("kitchn: skipped a task: {e}");
        }
        return Ok(open);
    }
    ids.iter()
        .map(|s| {
            let id = TaskId::new(s)?;
            home.load(&id).with_context(|| format!("loading task {id}"))
        })
        .collect()
}

pub fn run(json: bool, ids: &[String]) -> Result<()> {
    let home = Home::from_env()?;
    let rex = RexCli::from_env();
    let tasks = load_tasks(&home, ids)?;
    let mut out = std::io::stdout().lock();
    if json {
        let rows = tasks
            .iter()
            .map(|m| {
                let state = state_of(&home, m, &rex)?;
                let mut v = serde_json::to_value(m)?;
                if let Some(obj) = v.as_object_mut() {
                    obj.insert("state".into(), state.to_string().into());
                    obj.insert(
                        "output".into(),
                        output_path(&home, m).display().to_string().into(),
                    );
                }
                Ok(v)
            })
            .collect::<Result<Vec<_>>>()?;
        serde_json::to_writer(&mut out, &rows)?;
        writeln!(out)?;
        return Ok(());
    }
    if tasks.is_empty() {
        eprintln!("no open tasks");
        return Ok(());
    }
    writeln!(
        out,
        "{:<44} {:<9} {:<7} {:<14} OUTPUT",
        "TASK", "ROLE", "AGENT", "STATE"
    )?;
    for m in &tasks {
        let state = state_of(&home, m, &rex)?;
        writeln!(
            out,
            "{:<44} {:<9} {:<7} {:<14} {}",
            m.id,
            m.role,
            m.agent,
            state,
            output_path(&home, m).display()
        )?;
    }
    Ok(())
}
