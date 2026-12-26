//! The board's reader: a thread that reads the house in two parts. The
//! records (tasks, questions, sous-chefs) are files and come at once; the
//! board shows them first, each task's state as last settled. The slow
//! reads (each task's state from Rex and a cook's facts from git, a push
//! question's preview, the sous-chefs' panes, jobs, usage, disk, watcher)
//! then run on their own threads, a few at a time, and fill the board in as
//! each answers.
//!
//! The questions are read again every [`QUESTIONS`], apart from the
//! rounds: a new one shows within a second however slow the rest is.
//!
//! Tasks are placed in projects by their records: a root git has not
//! confirmed yet is confirmed here, and the records are placed again when
//! that moves a task. No more than six reads run at once, each in the
//! board's [`Scope`]: a Rex or git child past its deadline is killed with
//! what it started, and closing the board kills the rest. A Rex that gives
//! no answer leaves the task's last known state, marked as such.
//!
//! A read is never waited on past its limit ([`Pace`]): past it, its slot goes to
//! the next read and the board keeps what it last knew. A read still under
//! way is not started again, so a stuck Rex or git never piles up threads.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use kitchn_core::child::Scope;
use kitchn_core::{Home, Rex, RexCli, Role, TaskMeta, TaskState, state_of};

use super::{Records, Snapshot, assemble, read_records};
use crate::board_questions::QuestionRow;
use crate::lane::CookFacts;
use crate::push::PushPreview;

/// How long the board rests between two rounds of reads.
const REFRESH: Duration = Duration::from_secs(5);
/// How long one read holds its slot: past it, the board stops waiting.
const READ_LIMIT: Duration = Duration::from_secs(20);
/// How many reads run at once.
const PARALLEL: usize = 6;
/// The longest one Rex or git child of a board read may run.
pub(super) const CHILD_LIMIT: Duration = Duration::from_secs(10);
/// How often a round looks for reads past their limit.
const TICK: Duration = Duration::from_millis(250);
/// How often the questions are read again, between rounds too: a new one
/// shows within this.
const QUESTIONS: Duration = Duration::from_millis(500);

/// How often the reader reads, and how long it waits on one read.
#[derive(Debug, Clone, Copy)]
pub(super) struct Pace {
    /// The rest between two rounds.
    pub(super) refresh: Duration,
    /// How long one read holds its slot.
    pub(super) read_limit: Duration,
}

impl Pace {
    /// The live board's.
    pub(super) const LIVE: Self = Self {
        refresh: REFRESH,
        read_limit: READ_LIMIT,
    };
}

/// A task's state as read from Rex and, for a cook, its facts from git.
#[derive(Debug, Clone)]
pub(super) struct Look {
    pub(super) state: TaskState,
    pub(super) facts: Option<CookFacts>,
    /// What a finished cook's branch is ready for ([`crate::ready`]).
    pub(super) ready: Option<crate::ready::ReadyFor>,
    /// Where it stands by [`crate::planner::stand`], when that says.
    pub(super) stand: Option<crate::planner::Stand>,
    /// Why its state could not be read, when it could not.
    pub(super) error: Option<String>,
    /// When the read began (UTC, as [`crate::util::now_utc`]).
    pub(super) read_at: String,
}

impl Look {
    /// Reads task `m`'s look: a read error shows in the errors, and the
    /// state shown is the one the watcher settled, failed when it settled
    /// none. `None` when Rex gave no answer (it ran out of time, or the
    /// board is closing): that is no state.
    pub(super) fn read(
        home: &Home,
        rex: &impl Rex,
        open: &[TaskMeta],
        m: &TaskMeta,
    ) -> Option<Self> {
        let read_at = crate::util::now_utc();
        let read = state_of(home, m, rex);
        if let Err(kitchn_core::Error::Spawn { source, .. }) = &read
            && matches!(
                source.kind(),
                std::io::ErrorKind::TimedOut | std::io::ErrorKind::Interrupted
            )
        {
            return None;
        }
        let error = read.as_ref().err().map(|e| format!("{}: {e}", m.id));
        let state = crate::status::steady_state(home, m, read).unwrap_or(TaskState::Failed);
        let facts =
            (m.role == Role::Cook).then(|| crate::lane::cook_facts(home, rex, open, m, &state));
        let ready = (m.role == Role::Cook)
            .then(|| crate::ready::shown(home, m, &state))
            .flatten();
        let stand = crate::planner::stand(home, rex, m, &state);
        Some(Self {
            state,
            facts,
            ready,
            stand,
            error,
            read_at,
        })
    }
}

/// What the slow reads found so far, kept between rounds: a round shows
/// the last answer until a new one comes.
#[derive(Debug, Default)]
pub(super) struct Found {
    /// Each task's look, by task id.
    pub(super) looks: HashMap<String, Look>,
    /// A push question's preview, by asker and number.
    pub(super) pushes: HashMap<(String, u32), Option<PushPreview>>,
    /// Whether each sous-chef's pane answers, by name.
    /// `None`: Rex was asked and the agent is not known.
    pub(super) alive: HashMap<String, Option<bool>>,
    /// The jobs and the records or processes that could not be read.
    pub(super) jobs: Option<(Vec<crate::jobs::JobRow>, Vec<String>)>,
    /// The house's usage, disk and watcher.
    pub(super) house: Option<House>,
    /// The tasks whose state read is past its limit, by id.
    pub(super) overdue: HashSet<String>,
    /// The tasks whose last read got no answer from Rex, by id.
    pub(super) unanswered: HashSet<String>,
}

/// What the board shows of the house as a whole.
#[derive(Debug, Clone)]
pub(super) struct House {
    pub(super) usage: Vec<crate::usage::Reading>,
    pub(super) disk: Option<super::system::Disk>,
    pub(super) github: Vec<String>,
    pub(super) watcher: Option<crate::watch::Watcher>,
}

impl House {
    pub(super) fn read(home: &Home) -> Self {
        Self {
            usage: crate::usage::read(home),
            disk: super::system::Disk::of(home.root()),
            github: crate::github_budget::paused(home, crate::util::now_secs()),
            watcher: crate::watch::watcher(home),
        }
    }
}

/// What a slow read is of: one runs at a time per key.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Key {
    Task(String),
    Push(String, u32),
    Sous(String),
    Jobs,
    House,
    Root(PathBuf),
}

/// A slow read, with what it needs.
enum Job {
    Task {
        meta: Box<TaskMeta>,
        open: Arc<[TaskMeta]>,
    },
    Push {
        question: Box<QuestionRow>,
        open: Arc<[TaskMeta]>,
    },
    Sous {
        name: String,
        block: Option<kitchn_core::BlockId>,
    },
    Jobs,
    House,
    /// git's word on a task root's main checkout.
    Root(PathBuf),
}

impl Job {
    fn key(&self) -> Key {
        match self {
            Self::Task { meta, .. } => Key::Task(meta.id.to_string()),
            Self::Push { question, .. } => Key::Push(question.task.clone(), question.n),
            Self::Sous { name, .. } => Key::Sous(name.clone()),
            Self::Jobs => Key::Jobs,
            Self::House => Key::House,
            Self::Root(root) => Key::Root(root.clone()),
        }
    }

    /// Runs the read; this is what may take long.
    fn run(self, home: &Home, rex: &RexCli, project: Option<&str>) -> Answer {
        match self {
            Self::Task { meta, open } => {
                Answer::Task(meta.id.to_string(), Look::read(home, rex, &open, &meta))
            }
            Self::Push { question, open } => Answer::Push(
                question.task.clone(),
                question.n,
                super::push_preview(&question, &open),
            ),
            Self::Sous { name, block } => {
                // The reading `kitchn souschef list` gives, unknown included.
                let alive = crate::board_keep::agent(rex, home, &name, block.as_ref()).alive();
                Answer::Sous(name, alive)
            }
            Self::Jobs => Answer::Jobs(crate::jobs::rows(home, project)),
            Self::House => Answer::House(House::read(home)),
            Self::Root(root) => {
                let guess = crate::workspace::project_on_record(home, &root);
                crate::workspace::confirm_checkout(&root);
                let moved = crate::workspace::project_on_record(home, &root) != guess;
                Answer::Root(root, moved)
            }
        }
    }
}

/// A slow read's answer.
enum Answer {
    /// `None`: Rex gave no answer.
    Task(String, Option<Look>),
    Push(String, u32, Option<PushPreview>),
    Sous(String, Option<bool>),
    Jobs((Vec<crate::jobs::JobRow>, Vec<String>)),
    House(House),
    /// The root, and whether git's word moved its tasks to another project.
    Root(PathBuf, bool),
}

impl Answer {
    fn key(&self) -> Key {
        match self {
            Self::Task(id, _) => Key::Task(id.clone()),
            Self::Push(task, n, _) => Key::Push(task.clone(), *n),
            Self::Sous(name, _) => Key::Sous(name.clone()),
            Self::Jobs(_) => Key::Jobs,
            Self::House(_) => Key::House,
            Self::Root(root, _) => Key::Root(root.clone()),
        }
    }

    fn keep(self, found: &mut Found) {
        match self {
            Self::Task(id, Some(look)) => {
                found.unanswered.remove(&id);
                found.looks.insert(id, look);
            }
            Self::Task(id, None) => {
                found.unanswered.insert(id);
            }
            Self::Push(task, n, preview) => {
                found.pushes.insert((task, n), preview);
            }
            Self::Sous(name, alive) => {
                found.alive.insert(name, alive);
            }
            Self::Jobs(jobs) => found.jobs = Some(jobs),
            Self::House(house) => found.house = Some(house),
            // The reader places the records again (Reader::keep).
            Self::Root(..) => {}
        }
    }
}

/// What reaches the reader: an answer, or the owner asking for a refresh.
enum Msg {
    Answer(Answer),
    Refresh,
}

/// Where a round is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Reads are under way or queued.
    Reading,
    /// Every read answered or ran out of time: the next round starts then.
    Resting(Instant),
}

/// The reader's own state.
struct Reader {
    home: Home,
    rex: RexCli,
    project: Option<String>,
    pace: Pace,
    /// Bounds every child the reads start.
    scope: Scope,
    found: Found,
    records: Records,
    /// Reads not started yet.
    queue: VecDeque<Job>,
    /// Reads under way, and when each started.
    flight: HashMap<Key, Instant>,
    msgs: mpsc::Sender<Msg>,
    /// Held by every thread the reader starts: see [`Stopped`].
    alive: mpsc::Sender<()>,
}

impl Reader {
    /// Reads under way and within their limit: a round waits for these.
    fn active(&self) -> usize {
        self.flight
            .values()
            .filter(|t| t.elapsed() < self.pace.read_limit)
            .count()
    }

    /// Reads the records and queues every slow read not under way.
    fn start_round(&mut self) {
        let round = self.records.round.wrapping_add(1);
        self.records = read_records(&self.home, self.project.as_deref());
        self.records.round = round;
        // What left the board is not kept.
        let ids: HashSet<String> = self
            .records
            .tasks
            .iter()
            .map(|(m, _)| m.id.to_string())
            .collect();
        self.found.looks.retain(|id, _| ids.contains(id));
        let asked: HashSet<(String, u32)> = self
            .records
            .questions
            .iter()
            .map(|q| (q.task.clone(), q.n))
            .collect();
        self.found.pushes.retain(|k, _| asked.contains(k));
        let open: Arc<[TaskMeta]> = self.records.tasks.iter().map(|(m, _)| m.clone()).collect();
        let mut jobs: Vec<Job> = self
            .records
            .unconfirmed
            .iter()
            .cloned()
            .map(Job::Root)
            .collect();
        jobs.extend([Job::House, Job::Jobs]);
        jobs.extend(self.records.sous.iter().map(|s| Job::Sous {
            name: s.name.clone(),
            block: s.block.clone(),
        }));
        jobs.extend(self.records.tasks.iter().map(|(m, _)| Job::Task {
            meta: Box::new(m.clone()),
            open: Arc::clone(&open),
        }));
        jobs.extend(
            self.records
                .questions
                .iter()
                .filter(|q| super::asks_to_push(q))
                .map(|q| Job::Push {
                    question: Box::new(q.clone()),
                    open: Arc::clone(&open),
                }),
        );
        self.queue = jobs
            .into_iter()
            .filter(|j| !self.flight.contains_key(&j.key()))
            .collect();
        self.pump();
    }

    /// Starts queued reads while slots are free: every read under way holds
    /// one until it ends, which its children's deadlines bound.
    fn pump(&mut self) {
        while self.flight.len() < PARALLEL {
            let Some(job) = self.queue.pop_front() else {
                return;
            };
            let key = job.key();
            if self.flight.contains_key(&key) {
                continue;
            }
            self.flight.insert(key, Instant::now());
            let (home, rex, project, msgs, scope, alive) = (
                self.home.clone(),
                self.rex.clone(),
                self.project.clone(),
                self.msgs.clone(),
                self.scope.clone(),
                self.alive.clone(),
            );
            thread::spawn(move || {
                let answer = scope.enter(|| job.run(&home, &rex, project.as_deref()));
                // The board closed: nobody waits for it.
                let _ = msgs.send(Msg::Answer(answer));
                drop(alive);
            });
        }
    }

    /// Keeps an answer: its read is no longer under way. A root that git
    /// placed in another project has the records placed again.
    fn keep(&mut self, answer: Answer) {
        self.flight.remove(&answer.key());
        let moved = matches!(answer, Answer::Root(_, true));
        answer.keep(&mut self.found);
        if moved {
            self.place_again();
        }
    }

    /// Reads the records again within the round, and queues the state reads
    /// of tasks that came onto the board.
    fn place_again(&mut self) {
        let round = self.records.round;
        self.records = read_records(&self.home, self.project.as_deref());
        self.records.round = round;
        let open: Arc<[TaskMeta]> = self.records.tasks.iter().map(|(m, _)| m.clone()).collect();
        let queued: HashSet<Key> = self.queue.iter().map(Job::key).collect();
        let new: Vec<Job> = self
            .records
            .tasks
            .iter()
            .filter(|(m, _)| {
                let key = Key::Task(m.id.to_string());
                !self.found.looks.contains_key(m.id.as_str())
                    && !self.flight.contains_key(&key)
                    && !queued.contains(&key)
            })
            .map(|(m, _)| Job::Task {
                meta: Box::new(m.clone()),
                open: Arc::clone(&open),
            })
            .collect();
        self.queue.extend(new);
    }

    /// Reads the questions of the tasks and sous-chefs on the board again:
    /// whether any was asked or answered since. A new push question's
    /// preview is queued.
    fn reread_questions(&mut self) -> bool {
        let open: Vec<TaskMeta> = self.records.tasks.iter().map(|(m, _)| m.clone()).collect();
        let project = self.project.as_deref();
        let questions = super::board_questions(&self.home, project, &open, &self.records.sous);
        let answered = super::answered_questions(&self.home, &open, &self.records.sous);
        let key = |q: &QuestionRow| (q.task.clone(), q.n);
        let keys = |qs: &[QuestionRow]| qs.iter().map(key).collect::<Vec<_>>();
        if keys(&questions) == keys(&self.records.questions)
            && keys(&answered) == keys(&self.records.answered)
        {
            return false;
        }
        let open: Arc<[TaskMeta]> = open.into();
        let new: Vec<Job> = questions
            .iter()
            .filter(|q| super::asks_to_push(q) && !self.found.pushes.contains_key(&key(q)))
            .map(|q| Job::Push {
                question: Box::new(q.clone()),
                open: Arc::clone(&open),
            })
            .collect();
        self.queue.extend(new);
        self.records.questions = questions;
        self.records.answered = answered;
        true
    }

    /// Whether the round is over: nothing queued, nothing holding a slot.
    fn round_over(&self) -> bool {
        self.queue.is_empty() && self.active() == 0
    }

    /// Notes the tasks whose state read is past its limit: whether that
    /// changed.
    fn note_overdue(&mut self) -> bool {
        let limit = self.pace.read_limit;
        let overdue: HashSet<String> = self
            .flight
            .iter()
            .filter(|(_, at)| at.elapsed() >= limit)
            .filter_map(|(k, _)| match k {
                Key::Task(id) => Some(id.clone()),
                Key::Push(..) | Key::Sous(_) | Key::Jobs | Key::House | Key::Root(_) => None,
            })
            .collect();
        let changed = overdue != self.found.overdue;
        self.found.overdue = overdue;
        changed
    }

    fn snapshot(&self) -> Snapshot {
        assemble(&self.records, &self.found)
    }
}

/// What bounds the reader's threads.
pub(super) struct Bounds {
    /// Bounds every child the reads start.
    pub(super) scope: Scope,
    /// Held by every thread the reader starts, its reads' included, until
    /// it ends: its receiver disconnects once nothing of the reader runs.
    /// Nothing is sent on it.
    pub(super) alive: mpsc::Sender<()>,
}

/// Starts the reader: it sends a snapshot as soon as the records are read,
/// then again as slow reads answer; a message on `refresh` starts a new
/// round at once. It stops when the board does.
pub(super) fn spawn(
    refresh: mpsc::Receiver<()>,
    tx: mpsc::Sender<Snapshot>,
    home: Home,
    rex: RexCli,
    project: Option<String>,
    pace: Pace,
    bounds: Bounds,
) {
    let Bounds { scope, alive } = bounds;
    let (msgs, inbox) = mpsc::channel();
    let forward = msgs.clone();
    let forwarding = alive.clone();
    thread::spawn(move || {
        let _alive = forwarding;
        while refresh.recv().is_ok() {
            if forward.send(Msg::Refresh).is_err() {
                return;
            }
        }
    });
    thread::spawn(move || {
        let mut reader = Reader {
            home,
            rex,
            project,
            pace,
            scope,
            found: Found::default(),
            records: Records::default(),
            queue: VecDeque::new(),
            flight: HashMap::new(),
            msgs,
            alive,
        };
        run(&mut reader, &inbox, &tx);
    });
}

fn run(reader: &mut Reader, inbox: &mpsc::Receiver<Msg>, tx: &mpsc::Sender<Snapshot>) {
    let mut phase = Phase::Reading;
    reader.start_round();
    if tx.send(reader.snapshot()).is_err() {
        return;
    }
    let mut ask_again = Instant::now() + QUESTIONS;
    loop {
        let next = match phase {
            Phase::Reading => Instant::now() + TICK,
            Phase::Resting(until) => until,
        }
        .min(ask_again);
        let mut changed = false;
        let mut again = false;
        match inbox.recv_timeout(next.saturating_duration_since(Instant::now())) {
            Ok(Msg::Answer(a)) => {
                reader.keep(a);
                changed = true;
            }
            Ok(Msg::Refresh) => again = true,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            // The reader holds a sender: never.
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        }
        // Every answer already in, then one snapshot for them all.
        while let Ok(m) = inbox.try_recv() {
            match m {
                Msg::Answer(a) => {
                    reader.keep(a);
                    changed = true;
                }
                Msg::Refresh => again = true,
            }
        }
        // Questions are the most urgent: read apart from the rounds.
        if Instant::now() >= ask_again {
            ask_again = Instant::now() + QUESTIONS;
            changed |= reader.reread_questions();
        }
        changed |= reader.note_overdue();
        reader.pump();
        if phase == Phase::Reading && reader.round_over() {
            phase = Phase::Resting(Instant::now() + reader.pace.refresh);
        }
        let rested = matches!(phase, Phase::Resting(until) if Instant::now() >= until);
        // Asked for, a round starts at once: what is under way goes on.
        if again || rested {
            phase = Phase::Reading;
            reader.start_round();
            changed = true;
        }
        if changed && tx.send(reader.snapshot()).is_err() {
            return;
        }
    }
}
