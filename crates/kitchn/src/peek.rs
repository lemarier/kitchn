//! `kitchn peek <id>`: a task's latest screen and activity, without opening
//! its tab — for the sous-chef to see whether a cook is stuck.

use anyhow::Result;
use kitchn_core::{Home, Rex, RexCli, TaskId, recent_activity, state_of};

/// `kitchn peek ID [--lines N]`.
pub fn run_peek(id: &str, lines: usize) -> Result<()> {
    let home = Home::from_env()?;
    let rex = RexCli::from_env();
    let meta = home.load(&TaskId::new(id)?)?;
    let state = state_of(&home, &meta, &rex)?;
    println!(
        "{id} · {} · {state} · {}",
        meta.role,
        meta.branch.as_deref().unwrap_or("-")
    );
    println!("\n── activity (latest last)");
    let feed = recent_activity(&home, &meta.id, 12);
    if feed.is_empty() {
        println!("(nothing recorded)");
    }
    for a in &feed {
        let head = a.head.as_deref().map_or_else(String::new, |h| {
            format!(" @{h}{}", if a.dirty { "+" } else { "" })
        });
        println!("{}  {:<8}{head}  {}", a.at, a.kind, a.text);
    }
    println!("\n── screen (last {lines} lines)");
    match &meta.block {
        Some(b) => match rex.screen_tail(b, lines)? {
            Some(tail) => println!("{}", tail.trim_end()),
            None => println!("(its tab is closed)"),
        },
        None => println!("(no tab)"),
    }
    Ok(())
}
