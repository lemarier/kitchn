//! `kitchn todo next`: hands an idle sous-chef the next of its own to-dos.
//!
//! The watcher runs it every minute. A sous-chef gets one while it is at
//! rest ([`crate::compact::busy`]) and the house has room for another agent
//! ([`crate::load::room`]), as most to-dos start one: its soonest due, then
//! those without a due time, by number. One the owner asks it to do is on
//! that same list.
//!
//! A to-do is worth typing only at that moment, so it is never queued: what
//! it waits for is looked at again under the sous-chef's lock, right before
//! typing, and one that could not be typed is tried again the next minute.
//! That it is handed is saved before it is typed
//! ([`crate::todo::mark_handed`]) and taken back only when nothing was, so
//! it is handed at most once: a run that stops between the two leaves it
//! open on the list, as handed. The next one goes only after a turn that
//! started since, whether or not the one before was ticked: it may wait for
//! a worker or for an answer.

use std::fmt;

use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use kitchn_core::{Config, Home, RexCli};

use crate::compact::{Wait, busy, say};
use crate::keepalive::SousLock;
use crate::load::Full;
use crate::memory::Caller;
use crate::outbox::Held;
use crate::screen::{NotSent, Typed};
use crate::sous::Sous;
use crate::todo::Todo;
use crate::watch::EventLevel;

/// Why a sous-chef is handed nothing now.
#[derive(Debug, Clone, PartialEq)]
enum Hold {
    /// None of its to-dos is left to hand over, or the one that was is
    /// ticked meanwhile.
    Nothing,
    /// It is not at rest.
    Busy(Wait),
    /// It has not had a turn since the last one it was handed.
    Untaken,
    /// The house has no room for another agent.
    Full(Full),
}

impl fmt::Display for Hold {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Nothing => f.write_str("no to-do left to hand over"),
            Self::Busy(wait) => write!(f, "{wait}"),
            Self::Untaken => f.write_str("it has not started on the last to-do it was handed"),
            Self::Full(full) => write!(f, "{full}"),
        }
    }
}

/// The to-do to hand the sous-chef of `sous` now, or why none is. `room`
/// says whether the house has room for another agent; whether the sous-chef
/// is at rest is looked at last, as that changes soonest. Reads only.
fn due(
    home: &Home,
    rex: &RexCli,
    sous: &Sous<'_>,
    room: impl Fn() -> Result<std::result::Result<(), Full>>,
) -> Result<std::result::Result<Todo, Hold>> {
    let (rows, errors) = crate::todo::rows(home, Some(sous.name()));
    if let Some(e) = errors.first() {
        bail!("{e}");
    }
    let last = rows.iter().filter_map(|r| r.todo.handed_at.clone()).max();
    let Some(next) = rows.into_iter().map(|r| r.todo).find(Todo::to_hand) else {
        return Ok(Err(Hold::Nothing));
    };
    if let Err(full) = room()? {
        return Ok(Err(Hold::Full(full)));
    }
    if let Some(wait) = busy(home, rex, sous)? {
        return Ok(Err(Hold::Busy(wait)));
    }
    let started = crate::hook::last_prompt_at(home, &crate::sous::task_id(sous.name())?);
    if let (Some(last), Some(started)) = (&last, &started)
        && crate::hook::later_than(last, started)
    {
        return Ok(Err(Hold::Untaken));
    }
    Ok(Ok(next))
}

/// The line that hands `todo` over.
fn line(todo: &Todo) -> String {
    let about = todo
        .about
        .as_ref()
        .map(|a| format!(" (about {a})"))
        .unwrap_or_default();
    format!(
        "kitchn todo: next on your list, to-do {id}: {}{about}. Do it within your authority; what needs the owner's yes goes through kitchn ask. Tick it once it is done: kitchn todo done {id}",
        todo.text,
        id = todo.id,
    )
}

/// Hands the sous-chef of `sous` the to-do that is [`due`], looked for again
/// under its lock; or why none was.
///
/// The sous-chef's lock is held throughout; the house lock only while the
/// list is written, never while the line is typed ([`crate::pane_lock`]).
fn hand(
    home: &Home,
    rex: &RexCli,
    sous: &Sous<'_>,
    room: impl Fn() -> Result<std::result::Result<(), Full>>,
) -> Result<std::result::Result<Todo, Hold>> {
    let Some(lock) = SousLock::take(&sous.dir(), Duration::ZERO)? else {
        return Ok(Err(Hold::Busy(Wait::Held)));
    };
    let todo = match due(home, rex, sous, room)? {
        Ok(todo) => todo,
        Err(hold) => return Ok(Err(hold)),
    };
    let name = sous.name();
    let at = kitchn_core::now_utc_millis();
    if !crate::todo::mark_handed(home, name, todo.id, &at)? {
        return Ok(Err(Hold::Nothing));
    }
    let untyped = || {
        crate::todo::unmark_handed(home, name, todo.id, &at)
            .with_context(|| format!("to-do {} was not typed and stays marked handed", todo.id))
    };
    match crate::outbox::type_now(home, rex, sous, &line(&todo), &Held::by(&lock)) {
        Ok(Typed::Entered { .. }) => {
            let text = format!("idle: handed its to-do {}: {}", todo.id, todo.text);
            say(home, name, EventLevel::Info, &text);
            Ok(Ok(todo))
        }
        Ok(Typed::Busy(busy)) => {
            untyped()?;
            Ok(Err(Hold::Busy(Wait::Pane(busy))))
        }
        // It may have been sent: it stays handed.
        Err(e) if e.downcast_ref::<NotSent>().is_some() => {
            Err(e.context(format!("to-do {} may not have reached it", todo.id)))
        }
        Err(e) => {
            untyped()?;
            Err(e)
        }
    }
}

/// Whether the house has room for another agent now, none being paused for
/// its load.
fn room(home: &Home, rex: &RexCli, config: &Config) -> Result<std::result::Result<(), Full>> {
    if let Some(held) = crate::pause::hold(home, crate::util::now_secs())? {
        return Ok(Err(held));
    }
    Ok(crate::load::room(
        crate::queue::active_seen(home, rex)?,
        crate::load::max_agents(config),
        crate::load::now_or_read(home).as_ref(),
        config.load_threshold_percent,
    ))
}

/// Whether `caller` may hand the sous-chef of the project `name` a to-do:
/// the owner, and the watcher, any project's; a sous-chef its own.
///
/// # Errors
/// When the caller is a worker.
fn allowed(caller: &Caller, name: &str) -> Result<bool> {
    match caller {
        Caller::Owner => Ok(true),
        Caller::SousChef { project } => Ok(project == name),
        Caller::Worker(meta) => bail!("{} is a worker: it hands out no to-do", meta.id),
    }
}

/// `kitchn todo next [--confirm]`: each sous-chef the caller may act on in
/// turn, one's failure not stopping the others.
///
/// # Errors
/// When a worker runs it or kitchn cannot tell who does, the settings or the
/// sous-chefs' folder cannot be read, or one or more sous-chefs failed.
pub fn run(confirm: bool) -> Result<()> {
    let home = Home::from_env()?;
    let rex = RexCli::from_env();
    let caller = Caller::here(&home)?;
    let config = Config::load(&home)?;
    let mut failed = Vec::new();
    for name in crate::keepalive::recorded(&home)? {
        if !allowed(&caller, &name)? {
            continue;
        }
        let sous = Sous::new(&home, &name);
        let room = || room(&home, &rex, &config);
        // First without its lock, which others wait for.
        let done = due(&home, &rex, &sous, room).and_then(|due| {
            Ok(match due {
                Ok(_) if confirm => hand(&home, &rex, &sous, room)?
                    .ok()
                    .map(|todo| format!("handed to-do {}", todo.id)),
                Ok(todo) => Some(format!("would be handed to-do {}: {}", todo.id, todo.text)),
                Err(hold) => (!confirm).then(|| format!("not now: {hold}")),
            })
        });
        match done {
            Ok(Some(said)) => println!("{name}: {said}"),
            Ok(None) => {}
            Err(e) => {
                if confirm {
                    // The watcher keeps no output of its timers.
                    let text = format!("handing it a to-do: {e:#}");
                    say(&home, &name, EventLevel::Warn, &text);
                }
                failed.push(format!("{name}: {e:#}"));
            }
        }
    }
    if failed.is_empty() {
        return Ok(());
    }
    bail!("{}", failed.join("; "))
}

#[cfg(test)]
mod tests;
