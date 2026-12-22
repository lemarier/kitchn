//! The review queue: `kitchn expedite 610 604 585 --by …` queues several
//! changes, bottom of a stack first, then as given. Reviews start at most
//! [`AT_ONCE`] at a time, and none while the reviewing agent's usage has a
//! window under [`LOW_USAGE`] percent left; the heartbeat starts the rest
//! as reviews settle.

use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result};
use kitchn_core::{Agent, Home, RexCli, Role, TaskState, state_of};
use serde::{Deserialize, Serialize};

use super::stack::{self, Lineage};
use crate::expedite::{StartOpts, Started};
use crate::repo::Repo;
use crate::usage::{Provider, Reading};
use crate::util::{now_secs, now_utc};

/// The most reviews running at once.
pub const AT_ONCE: usize = 2;
/// Under this much left of any usage window, queued reviews wait.
pub const LOW_USAGE: f64 = 10.0;
/// A start that has not finished after this long (its process died) is
/// given up, so the entry does not wait forever.
const START_PATIENCE_SECS: u64 = 600;

/// Where an entry is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum Status {
    /// Waiting its turn.
    Queued,
    /// A start is under way since `at` (seconds since 1970).
    Starting {
        /// When it began.
        at: u64,
    },
    /// Its review started (or carried over) as `task`.
    Started {
        /// The review's task id.
        task: String,
    },
    /// Its start failed: why. It is not retried by itself.
    Failed {
        /// Why.
        why: String,
    },
}

/// One queued change.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    /// Its repository (`owner/name`).
    pub repo: String,
    /// The checkout it was queued from.
    pub root: PathBuf,
    /// Its number.
    pub number: u64,
    /// When the owner needs it, in seconds since 1970.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due: Option<u64>,
    /// The reviewing agent asked for, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<Agent>,
    /// Its model asked for, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// When it was queued (UTC).
    pub added_at: String,
    /// Where it is.
    pub status: Status,
}

/// The queue, in review order.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Queue {
    /// Its entries.
    #[serde(default)]
    pub entries: Vec<Entry>,
    /// Why queued reviews wait, when they do.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting: Option<String>,
}

fn path(home: &Home) -> PathBuf {
    home.root().join("desk").join("queue.json")
}

/// The queue as saved; none yet is an empty one.
///
/// # Errors
/// When it exists but cannot be read.
pub fn load(home: &Home) -> Result<Queue> {
    let p = path(home);
    match fs::read_to_string(&p) {
        Ok(text) => serde_json::from_str(&text).with_context(|| format!("reading {}", p.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Queue::default()),
        Err(e) => Err(e).with_context(|| format!("reading {}", p.display())),
    }
}

/// Saves the queue whole: written beside, then renamed into place.
fn save(home: &Home, queue: &Queue) -> Result<()> {
    let p = path(home);
    if let Some(dir) = p.parent() {
        kitchn_core::private::create_dir_all(dir)
            .with_context(|| format!("creating {}", dir.display()))?;
    }
    let tmp = p.with_extension("json.tmp");
    kitchn_core::private::write(&tmp, format!("{}\n", serde_json::to_string_pretty(queue)?))
        .with_context(|| format!("writing {}", tmp.display()))?;
    fs::rename(&tmp, &p).with_context(|| format!("writing {}", p.display()))
}

/// Changes the queue under the house lock.
fn edit<T>(home: &Home, change: impl FnOnce(&mut Queue) -> T) -> Result<T> {
    let _held = home.lock()?;
    let mut queue = load(home)?;
    let out = change(&mut queue);
    save(home, &queue)?;
    Ok(out)
}

/// Adds `numbers` (in review order) for `repo`; one already waiting keeps
/// its place and takes the new deadline.
fn add(queue: &mut Queue, repo: &Repo, numbers: &[u64], opts: &StartOpts, now: &str) {
    for n in numbers {
        let waiting = queue.entries.iter_mut().find(|e| {
            e.repo == repo.slug
                && e.number == *n
                && matches!(e.status, Status::Queued | Status::Starting { .. })
        });
        if let Some(e) = waiting {
            e.due = opts.due.or(e.due);
            continue;
        }
        queue.entries.push(Entry {
            repo: repo.slug.clone(),
            root: repo.root.clone(),
            number: *n,
            due: opts.due,
            agent: opts.agent,
            model: opts.model.clone(),
            added_at: now.to_owned(),
            status: Status::Queued,
        });
    }
}

/// `kitchn expedite <n> <n>… [--by …]`: checks every change, queues them
/// bottom of stack first, then starts what the limits allow.
///
/// # Errors
/// When a change is not open or the code host cannot be asked; nothing is
/// queued then.
pub fn run_queue(
    home: &Home,
    rex: &RexCli,
    repo: &Repo,
    numbers: &[u64],
    opts: &StartOpts,
) -> Result<()> {
    let mut parents = Vec::with_capacity(numbers.len());
    for n in numbers {
        let change = repo.host.change_head(*n)?;
        crate::expedite::require_open(&change)?;
        if let Lineage::Stacked(p) = stack::parent_of(&repo.host, &change)? {
            parents.push((*n, p.number));
        }
    }
    let order = stack::bottom_first(numbers, |n| {
        parents.iter().find(|(c, _)| *c == n).map(|(_, p)| *p)
    });
    edit(home, |q| add(q, repo, &order, opts, &now_utc()))?;
    let listed: Vec<String> = order.iter().map(|n| format!("#{n}")).collect();
    println!("queued {} in {}", listed.join(" "), repo.name);
    pump(home, rex, true);
    Ok(())
}

/// The provider whose usage an agent spends.
const fn provider(agent: Agent) -> Provider {
    match agent {
        Agent::Claude => Provider::Claude,
        Agent::Codex => Provider::Codex,
    }
}

/// Why a review by `agent` must wait, given `readings`: a window with less
/// than [`LOW_USAGE`] percent left. No reading is no reason to wait.
#[must_use]
pub fn usage_wait(readings: &[Reading], agent: Agent) -> Option<String> {
    let want = provider(agent);
    readings
        .iter()
        .filter(|r| r.provider == want)
        .flat_map(|r| r.windows.iter())
        .filter(|w| w.remaining_percent() < LOW_USAGE)
        .min_by(|a, b| a.remaining_percent().total_cmp(&b.remaining_percent()))
        .map(|w| {
            let reset = w.resets_at.map_or_else(String::new, |at| {
                format!(", resets {}", kitchn_core::utc_from_unix(at))
            });
            format!(
                "{want} has {:.0}% left of a {}-minute window{reset}: queued reviews wait",
                w.remaining_percent(),
                w.minutes
            )
        })
}

/// The entries `pump` starts now: at most `slots`, the first queued ones.
fn next(queue: &Queue, slots: usize) -> Vec<usize> {
    queue
        .entries
        .iter()
        .enumerate()
        .filter(|(_, e)| e.status == Status::Queued)
        .map(|(i, _)| i)
        .take(slots)
        .collect()
}

/// Reviews running now, house-wide.
fn running(home: &Home, rex: &RexCli) -> usize {
    home.open_tasks().map_or(0, |(open, _)| {
        open.iter()
            .filter(|m| m.role == Role::Expediter && m.block.is_some() && m.done.is_none())
            .filter(|m| {
                matches!(
                    state_of(home, m, rex),
                    Ok(TaskState::Starting | TaskState::Working)
                )
            })
            .count()
    })
}

/// Gives up starts that never finished.
fn expire(queue: &mut Queue, now: u64) {
    for e in &mut queue.entries {
        if let Status::Starting { at } = e.status
            && now.saturating_sub(at) > START_PATIENCE_SECS
        {
            e.status = Status::Failed {
                why: "its start did not finish".into(),
            };
        }
    }
}

/// Starts the next queued reviews the limits allow: free slots under
/// [`AT_ONCE`], and enough usage left. With `confirm` false it only says
/// what it would start. A failure is kept on its entry and reported.
pub fn pump(home: &Home, rex: &RexCli, confirm: bool) {
    let pumping = Pumping {
        confirm,
        readings: &crate::usage::read(home),
        running: &|| running(home, rex),
        start: &|e: &Entry| start(home, rex, e),
    };
    if let Err(e) = pump_in(home, &pumping) {
        eprintln!("kitchn: review queue: {e}");
    }
}

/// What a pump acts with: whether it acts, the usage it reads, how many
/// reviews run, and how it starts one.
struct Pumping<'a> {
    confirm: bool,
    readings: &'a [Reading],
    running: &'a dyn Fn() -> usize,
    start: &'a dyn Fn(&Entry) -> Result<Started>,
}

/// Whether any entry waits or is starting.
fn waits(q: &Queue) -> bool {
    q.entries
        .iter()
        .any(|e| matches!(e.status, Status::Queued | Status::Starting { .. }))
}

/// Picks the entries to start under one hold of the house lock: counts
/// the reviews running and the starts already claimed, then marks the
/// picked ones starting and saves, so two pumps at once never start more
/// than [`AT_ONCE`] between them. Returns them with their places.
fn claim(home: &Home, p: &Pumping<'_>, now: u64) -> Result<Vec<(usize, Entry)>> {
    let _held = home.lock()?;
    let mut q = load(home)?;
    expire(&mut q, now);
    let starting = q
        .entries
        .iter()
        .filter(|e| matches!(e.status, Status::Starting { .. }))
        .count();
    let slots = AT_ONCE.saturating_sub((p.running)().saturating_add(starting));
    let mut picked = Vec::new();
    for i in next(&q, slots) {
        let Some(entry) = q.entries.get(i).cloned() else {
            continue;
        };
        if let Some(why) = usage_wait(p.readings, entry_agent(home, &entry)) {
            q.waiting = Some(why);
            break;
        }
        q.waiting = None;
        if p.confirm
            && let Some(e) = q.entries.get_mut(i)
        {
            e.status = Status::Starting { at: now };
        }
        picked.push((i, entry));
    }
    save(home, &q)?;
    Ok(picked)
}

fn pump_in(home: &Home, p: &Pumping<'_>) -> Result<()> {
    if !waits(&load(home)?) {
        return Ok(());
    }
    let picked = claim(home, p, now_secs())?;
    if !p.confirm {
        if let Some(why) = load(home)?.waiting {
            println!("would wait: {why}");
        }
        for (_, e) in &picked {
            println!("would start the review of {} #{}", e.repo, e.number);
        }
        return Ok(());
    }
    for (i, entry) in picked {
        let status = match (p.start)(&entry) {
            Ok(Started::Launched(id) | Started::Carried { id, .. }) => Status::Started {
                task: id.to_string(),
            },
            Err(e) => {
                eprintln!("kitchn: #{} not started: {e:#}", entry.number);
                Status::Failed {
                    why: format!("{e:#}"),
                }
            }
        };
        edit(home, |q| {
            if let Some(e) = q.entries.get_mut(i)
                && e.number == entry.number
                && e.repo == entry.repo
            {
                e.status = status;
            }
        })?;
    }
    Ok(())
}

/// The agent an entry's review runs with.
fn entry_agent(home: &Home, entry: &Entry) -> Agent {
    entry.agent.unwrap_or_else(|| {
        crate::launch::project_config(home, &entry.root).map_or(Agent::Codex, |c| {
            c.worker(kitchn_core::Post::Expediter, None, None, Agent::Codex)
                .0
        })
    })
}

fn start(home: &Home, rex: &RexCli, entry: &Entry) -> Result<Started> {
    let repo = Repo::resolve(&entry.root)?;
    if repo.slug != entry.repo {
        anyhow::bail!(
            "{} now resolves to {}, not {}",
            entry.root.display(),
            repo.slug,
            entry.repo
        );
    }
    let opts = StartOpts {
        agent: entry.agent,
        model: entry.model.clone(),
        due: entry.due,
        ..StartOpts::default()
    };
    crate::expedite::start(home, rex, &repo, entry.number, &opts)
}

/// The queue's lines, as `kitchn expedite` and the board show them.
#[must_use]
pub fn lines(queue: &Queue, now: u64) -> Vec<String> {
    let mut out: Vec<String> = queue
        .entries
        .iter()
        .filter(|e| !matches!(e.status, Status::Started { .. }))
        .map(|e| {
            let state = match &e.status {
                Status::Queued => "queued".to_owned(),
                Status::Starting { .. } => "starting".to_owned(),
                Status::Started { task } => format!("started {task}"),
                Status::Failed { why } => format!("failed: {why}"),
            };
            let due = e
                .due
                .map(|d| format!(" · {}", super::due::countdown(d, now)))
                .unwrap_or_default();
            format!("{} #{} {state}{due}", e.repo, e.number)
        })
        .collect();
    if let Some(why) = &queue.waiting {
        out.push(why.clone());
    }
    out
}

/// `kitchn expedite` with no number: the queue.
///
/// # Errors
/// When it cannot be read.
pub fn show(home: &Home) -> Result<()> {
    let queue = load(home)?;
    let lines = lines(&queue, now_secs());
    if lines.is_empty() {
        println!("no reviews queued");
    }
    for l in lines {
        println!("{l}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::code_host::CodeHost;
    use crate::usage::Window;

    fn repo() -> Repo {
        Repo {
            root: PathBuf::from("/r/shop"),
            name: "shop".into(),
            project: "shop".into(),
            slug: "acme/shop".into(),
            host: CodeHost::from_repo("acme/shop", PathBuf::from("gh")),
        }
    }

    fn reading(provider: Provider, used: f64) -> Reading {
        Reading {
            provider,
            windows: vec![Window {
                minutes: 300,
                used_percent: used,
                resets_at: Some(4_000_000_000),
                at: 1,
                overage: false,
            }],
        }
    }

    #[test]
    fn reviews_wait_while_their_agent_s_window_is_under_a_tenth() {
        let low = [
            reading(Provider::Codex, 93.0),
            reading(Provider::Claude, 10.0),
        ];
        let why = usage_wait(&low, Agent::Codex).unwrap_or_default();
        assert!(
            why.starts_with("codex has 7% left of a 300-minute window"),
            "{why}"
        );
        assert_eq!(usage_wait(&low, Agent::Claude), None, "claude has 90% left");
        assert_eq!(usage_wait(&[], Agent::Codex), None, "no reading");
        assert_eq!(
            usage_wait(&[reading(Provider::Codex, 90.0)], Agent::Codex),
            None,
            "exactly a tenth left still starts"
        );
    }

    #[test]
    fn at_most_two_start_and_only_queued_ones() {
        let mut q = Queue::default();
        let opts = StartOpts::default();
        add(&mut q, &repo(), &[585, 604, 610], &opts, "t");
        assert_eq!(next(&q, AT_ONCE), [0, 1]);
        assert_eq!(next(&q, 0), Vec::<usize>::new());
        if let Some(e) = q.entries.first_mut() {
            e.status = Status::Started { task: "x".into() };
        }
        assert_eq!(next(&q, AT_ONCE), [1, 2]);
    }

    #[test]
    fn queuing_again_keeps_the_place_and_takes_the_new_deadline() {
        let mut q = Queue::default();
        add(&mut q, &repo(), &[585, 604], &StartOpts::default(), "t");
        let later = StartOpts {
            due: Some(99),
            ..StartOpts::default()
        };
        add(&mut q, &repo(), &[604, 700], &later, "t2");
        let got: Vec<(u64, Option<u64>)> = q.entries.iter().map(|e| (e.number, e.due)).collect();
        assert_eq!(got, [(585, None), (604, Some(99)), (700, Some(99))]);
    }

    #[test]
    fn two_pumps_at_once_start_two_of_four_between_them() {
        use std::sync::Mutex;
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        edit(&home, |q| {
            add(q, &repo(), &[1, 2, 3, 4], &StartOpts::default(), "t");
        })
        .unwrap_or_else(|e| unreachable!("{e}"));
        let started: Mutex<Vec<u64>> = Mutex::new(Vec::new());
        // Every review started keeps running; a start takes a while.
        let running = || started.lock().map_or(0, |s| s.len());
        let start = |e: &Entry| {
            std::thread::sleep(std::time::Duration::from_millis(50));
            started
                .lock()
                .map_err(|_| anyhow::anyhow!("poisoned"))?
                .push(e.number);
            let id = kitchn_core::TaskId::new(&format!("shop-pr{}-abcdef0", e.number))?;
            Ok(Started::Launched(id))
        };
        let pump = || {
            pump_in(
                &home,
                &Pumping {
                    confirm: true,
                    readings: &[],
                    running: &running,
                    start: &start,
                },
            )
        };
        std::thread::scope(|s| {
            let a = s.spawn(pump);
            let b = s.spawn(pump);
            for h in [a, b] {
                assert!(h.join().is_ok_and(|r| r.is_ok()));
            }
        });
        let mut got = started.lock().map(|s| s.clone()).unwrap_or_default();
        got.sort_unstable();
        assert_eq!(got, [1, 2], "never more than two at once");
        let q = load(&home).unwrap_or_else(|e| unreachable!("{e}"));
        let waiting: Vec<u64> = q
            .entries
            .iter()
            .filter(|e| e.status == Status::Queued)
            .map(|e| e.number)
            .collect();
        assert_eq!(waiting, [3, 4]);
    }

    #[test]
    fn a_pump_waits_for_usage_without_claiming() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        edit(&home, |q| add(q, &repo(), &[1], &StartOpts::default(), "t"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let low = [reading(Provider::Codex, 95.0)];
        let pumping = Pumping {
            confirm: true,
            readings: &low,
            running: &|| 0,
            start: &|_: &Entry| anyhow::bail!("must not start"),
        };
        assert!(pump_in(&home, &pumping).is_ok());
        let q = load(&home).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(q.entries.first().map(|e| &e.status), Some(&Status::Queued));
        assert!(
            q.waiting
                .is_some_and(|w| w.starts_with("codex has 5% left"))
        );
    }

    #[test]
    fn a_start_that_never_finished_is_given_up() {
        let mut q = Queue::default();
        add(&mut q, &repo(), &[1, 2], &StartOpts::default(), "t");
        if let Some(e) = q.entries.first_mut() {
            e.status = Status::Starting { at: 100 };
        }
        expire(&mut q, 100 + START_PATIENCE_SECS);
        assert_eq!(
            q.entries.first().map(|e| &e.status),
            Some(&Status::Starting { at: 100 })
        );
        expire(&mut q, 101 + START_PATIENCE_SECS);
        assert!(matches!(
            q.entries.first().map(|e| &e.status),
            Some(Status::Failed { .. })
        ));
    }

    #[test]
    fn the_queue_shows_what_waits_with_its_countdown() {
        let mut q = Queue::default();
        let opts = StartOpts {
            due: Some(7_200),
            ..StartOpts::default()
        };
        add(&mut q, &repo(), &[585, 604], &opts, "t");
        if let Some(e) = q.entries.first_mut() {
            e.status = Status::Started { task: "x".into() };
        }
        q.waiting = Some("codex has 7% left".into());
        assert_eq!(
            lines(&q, 0),
            ["acme/shop #604 queued · due in 2h 0m", "codex has 7% left"]
        );
    }

    #[test]
    fn the_queue_reads_back_what_it_saved_and_an_absent_one_is_empty() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        assert_eq!(load(&home).ok(), Some(Queue::default()));
        edit(&home, |q| add(q, &repo(), &[5], &StartOpts::default(), "t"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(load(&home).map(|q| q.entries.len()).ok(), Some(1));
        fs::write(path(&home), "{nope").unwrap_or_else(|e| unreachable!("{e}"));
        assert!(
            load(&home).is_err(),
            "an unreadable queue is not an empty one"
        );
    }
}
