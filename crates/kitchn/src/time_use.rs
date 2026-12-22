//! Where a task's time goes: build, test, think, wait, other or idle, from
//! what kitchn already records of it.
//!
//! - Its commands, from its hooks' `runs.jsonl` (start, end, the command).
//!   A command in the foreground counts while it runs; one the agent sent
//!   to the background counts until the agent's next turn starts, which is
//!   when its tool tells it the command ended.
//! - Its turns, from `turns.jsonl`, which its prompt and stop hooks append
//!   to ([`log_turn`]): a turn runs from the prompt to the stop.
//! - What it waits on: its questions until they are answered, and its
//!   inspections (from the run ledger) until they end.
//!
//! Each stretch of time is given one kind, in this order: the command
//! running in the foreground (test, then build, then wait, then other);
//! else think while a turn runs; else a background build or test; else wait
//! while a question, an inspection or a background wait is open; else a
//! background command of another kind; else idle.
//!
//! Nothing new is stored but the turns' times. What is shown of a command
//! is its program and first argument (`cargo test`), never the rest of its
//! line. Each log is read from its last [`READ_CAP`] bytes.

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::path::Path;

use anyhow::Result;
use kitchn_core::{Home, RunEntry, TaskId, TaskMeta};
use serde::{Deserialize, Serialize};

use crate::hook::RunEvent;
use crate::human::{Cell, Look, Table};

/// The turn log's file in a task's folder.
const TURNS: &str = "turns.jsonl";

/// A turn log stops growing past this size: some 15,000 turns.
const TURN_LOG_CAP: u64 = 1 << 20;

/// How much of each log's end is read.
const READ_CAP: u64 = 4 << 20;

/// The longest program or argument shown, in characters.
const WORD_CHARS: usize = 32;

/// How many programs `kitchn stats time <task>` lists.
const TOP_PROGRAMS: usize = 8;

/// What a task did in one stretch of time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Spent {
    /// Compiling, linting, formatting.
    Build,
    /// Running tests or a check that runs them.
    Test,
    /// A turn of the model with no command running.
    Think,
    /// Sleeping, polling, waiting on a process, an inspection or a question.
    Wait,
    /// Any other command.
    Other,
    /// None of these: the agent sat at its prompt.
    Idle,
}

impl Spent {
    /// Every kind, in the order a line lists them.
    pub const ALL: [Self; 6] = [
        Self::Build,
        Self::Test,
        Self::Think,
        Self::Wait,
        Self::Other,
        Self::Idle,
    ];

    /// Its word on screen.
    #[must_use]
    pub const fn word(self) -> &'static str {
        match self {
            Self::Build => "build",
            Self::Test => "test",
            Self::Think => "think",
            Self::Wait => "wait",
            Self::Other => "other",
            Self::Idle => "idle",
        }
    }

    /// Its slot in [`Totals`].
    const fn slot(self) -> usize {
        match self {
            Self::Build => 0,
            Self::Test => 1,
            Self::Think => 2,
            Self::Wait => 3,
            Self::Other => 4,
            Self::Idle => 5,
        }
    }
}

/// One mark in a task's turn log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "lowercase")]
pub enum TurnMark {
    /// A turn started (the prompt hook).
    Prompt {
        /// When (UTC, to the millisecond).
        at: String,
    },
    /// A turn ended (the stop hook, when it let the agent stop).
    Stop {
        /// When (UTC, to the millisecond).
        at: String,
    },
}

/// Appends `mark` to `id`'s turn log, unless the log reached
/// [`TURN_LOG_CAP`]. Best effort: a hook never fails.
pub fn log_turn(home: &Home, id: &TaskId, mark: &TurnMark) {
    let path = home.task_dir(id).join(TURNS);
    // Past the cap no turn starts, but the stop of one that started is
    // still written: an open turn would count as thinking to the end.
    let full = fs::metadata(&path).is_ok_and(|m| m.len() >= TURN_LOG_CAP);
    let closes_a_turn = matches!(mark, TurnMark::Stop { .. }) && last_is_prompt(&path);
    if full && !closes_a_turn {
        return;
    }
    let Ok(line) = serde_json::to_string(mark) else {
        return;
    };
    if let Ok(mut f) = kitchn_core::private::options()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(f, "{line}");
    }
}

/// Whether the turn log's last mark is a prompt: a turn is open.
fn last_is_prompt(path: &Path) -> bool {
    let Ok(mut f) = fs::File::open(path) else {
        return false;
    };
    let len = f.metadata().map_or(0, |m| m.len());
    let mut bytes = Vec::new();
    if f.seek(SeekFrom::Start(len.saturating_sub(256))).is_err()
        || f.read_to_end(&mut bytes).is_err()
    {
        return false;
    }
    String::from_utf8_lossy(&bytes)
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .and_then(|l| serde_json::from_str::<TurnMark>(l).ok())
        .is_some_and(|m| matches!(m, TurnMark::Prompt { .. }))
}

/// The last [`READ_CAP`] bytes of a file, from its first whole line; empty
/// when it cannot be read.
fn tail(path: &Path) -> String {
    let Ok(mut f) = fs::File::open(path) else {
        return String::new();
    };
    let len = f.metadata().map_or(0, |m| m.len());
    let from = len.saturating_sub(READ_CAP);
    if f.seek(SeekFrom::Start(from)).is_err() {
        return String::new();
    }
    let mut bytes = Vec::new();
    if f.read_to_end(&mut bytes).is_err() {
        return String::new();
    }
    let text = String::from_utf8_lossy(&bytes).into_owned();
    if from == 0 {
        return text;
    }
    text.split_once('\n')
        .map(|(_, rest)| rest.to_owned())
        .unwrap_or_default()
}

/// A time as kitchn writes it, in milliseconds since 1970.
fn millis(at: &str) -> Option<u64> {
    let nanos = kitchn_core::unix_nanos_from_utc(at)?;
    u64::try_from(nanos / 1_000_000).ok()
}

/// `word` as shown: secrets out, at most [`WORD_CHARS`] characters.
fn shown(word: &str) -> String {
    kitchn_core::redact(word).chars().take(WORD_CHARS).collect()
}

/// Words that run the command after them.
const WRAPPERS: [&str; 10] = [
    "timeout", "time", "nice", "env", "exec", "command", "do", "then", "else", "nohup",
];

/// One step of a shell command, read: its program's file name, its first
/// argument that is not a flag, and the step's whole text.
struct Step<'a> {
    program: &'a str,
    arg: Option<&'a str>,
    text: &'a str,
}

/// `step`'s program and first argument, set-up words and wrappers skipped:
/// `X=1 timeout 600 cargo -q test -p a` reads as `cargo` `test`.
fn read_step(text: &str) -> Option<Step<'_>> {
    let mut words = text.split_whitespace().peekable();
    let program = loop {
        let w = words.next()?;
        let assignment = w.split_once('=').is_some_and(|(k, _)| {
            !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        });
        if assignment || w == "!" || w == "(" || w == "{" {
            continue;
        }
        let name = w.trim_start_matches('(').rsplit('/').next().unwrap_or(w);
        if WRAPPERS.contains(&name) {
            // A wrapper's own flags and numbers (`timeout 600s`, `nice -n 5`).
            let own = |n: &&str| {
                n.starts_with('-') || n.trim_end_matches(['s', 'm', 'h']).parse::<f64>().is_ok()
            };
            while words.peek().is_some_and(own) {
                words.next();
            }
            continue;
        }
        break name;
    };
    let arg = words.find(|w| !w.starts_with('-') && !w.starts_with('+'));
    Some(Step { program, arg, text })
}

/// What one step does.
fn step_kind(s: &Step<'_>) -> Spent {
    let arg = s.arg.unwrap_or_default();
    let has = |word: &str| s.text.split_whitespace().any(|w| w == word);
    match s.program {
        "sleep" | "wait" => Spent::Wait,
        "kitchn" if matches!(arg, "wait" | "wait-proc") => Spent::Wait,
        "kitchn" if arg == "ci" && has("--wait") => Spent::Wait,
        "gh" if has("watch") || has("--watch") => Spent::Wait,
        "cargo" => match arg {
            "test" | "t" | "nextest" | "bench" => Spent::Test,
            "build" | "b" | "check" | "c" | "clippy" | "doc" | "fmt" | "run" | "r" | "install"
            | "llvm-cov" => Spent::Build,
            _ => Spent::Other,
        },
        "just" | "make" | "gmake" => {
            if ["test", "check", "e2e", "ci"]
                .iter()
                .any(|t| arg.contains(t))
            {
                Spent::Test
            } else {
                Spent::Build
            }
        }
        "npm" | "pnpm" | "yarn" | "bun" | "deno" => {
            if arg == "test" || arg == "t" || has("test") || has("vitest") || has("jest") {
                Spent::Test
            } else if matches!(arg, "install" | "i" | "ci" | "build")
                || has("build")
                || has("lint")
                || has("typecheck")
            {
                Spent::Build
            } else {
                Spent::Other
            }
        }
        "npx" | "pnpx" | "bunx" => match arg {
            "vitest" | "jest" | "playwright" | "mocha" => Spent::Test,
            "tsc" | "eslint" | "prettier" | "biome" | "vite" | "webpack" | "esbuild" => {
                Spent::Build
            }
            _ => Spent::Other,
        },
        "go" | "swift" => match arg {
            "test" => Spent::Test,
            "build" | "vet" | "install" | "run" => Spent::Build,
            _ => Spent::Other,
        },
        "xcodebuild" if has("test") => Spent::Test,
        "pytest" | "vitest" | "jest" | "rspec" | "ctest" | "tox" | "nox" => Spent::Test,
        "python" | "python3" if has("pytest") || has("unittest") => Spent::Test,
        "tsc" | "rustc" | "rustfmt" | "clippy-driver" | "swiftc" | "clang" | "gcc" | "cc"
        | "cmake" | "ninja" | "wasm-pack" | "xcodebuild" | "gradle" | "mvn" | "eslint"
        | "prettier" => Spent::Build,
        _ => Spent::Other,
    }
}

/// How much a kind outranks another when one command does both:
/// `cargo build && cargo test` is a test.
const fn rank(kind: Spent) -> u8 {
    match kind {
        Spent::Test => 4,
        Spent::Build => 3,
        Spent::Wait => 2,
        Spent::Other | Spent::Think | Spent::Idle => 1,
    }
}

/// A shell's `-c` script, unquoted: `bash -lc 'cargo test'` reads as
/// `cargo test`.
fn shell_script(step: &str) -> Option<&str> {
    let mut words = step.split_whitespace();
    let program = words.next()?.rsplit('/').next()?;
    if !matches!(program, "sh" | "bash" | "zsh" | "dash") {
        return None;
    }
    let flag = words.next()?;
    if !(flag.starts_with('-') && flag.ends_with('c')) {
        return None;
    }
    let at = step.find(flag)?.checked_add(flag.len())?;
    Some(step.get(at..)?.trim().trim_matches(['\'', '"']))
}

/// What a command line does, and its program and first argument
/// (`cargo test`), from the step that decides it.
#[must_use]
pub fn classify(command: &str) -> (Spent, String) {
    classify_at(command, 0)
}

fn classify_at(command: &str, depth: u8) -> (Spent, String) {
    let mut best: Option<(Spent, String)> = None;
    for part in command
        .split(['\n', ';', '|', '&'])
        .map(str::trim)
        .filter(|p| !p.is_empty())
    {
        let found = match shell_script(part) {
            Some(script) if depth < 2 => classify_at(script, depth.saturating_add(1)),
            Some(_) | None => {
                let Some(step) = read_step(part) else {
                    continue;
                };
                let label = match step.arg {
                    Some(a) => format!("{} {}", shown(step.program), shown(a)),
                    None => shown(step.program),
                };
                (step_kind(&step), label)
            }
        };
        if best
            .as_ref()
            .is_none_or(|(kind, _)| rank(found.0) > rank(*kind))
        {
            best = Some(found);
        }
    }
    best.unwrap_or((Spent::Other, String::new()))
}

/// Seconds spent on each kind.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Totals {
    /// Building.
    pub build: u64,
    /// Testing.
    pub test: u64,
    /// Thinking.
    pub think: u64,
    /// Waiting.
    pub wait: u64,
    /// Other commands.
    pub other: u64,
    /// Idle.
    pub idle: u64,
}

impl Totals {
    /// Seconds spent on `kind`.
    #[must_use]
    pub const fn get(&self, kind: Spent) -> u64 {
        match kind {
            Spent::Build => self.build,
            Spent::Test => self.test,
            Spent::Think => self.think,
            Spent::Wait => self.wait,
            Spent::Other => self.other,
            Spent::Idle => self.idle,
        }
    }

    fn add(&mut self, kind: Spent, secs: u64) {
        let slot = match kind {
            Spent::Build => &mut self.build,
            Spent::Test => &mut self.test,
            Spent::Think => &mut self.think,
            Spent::Wait => &mut self.wait,
            Spent::Other => &mut self.other,
            Spent::Idle => &mut self.idle,
        };
        *slot = slot.saturating_add(secs);
    }

    /// `self` and `other` together.
    #[must_use]
    pub fn plus(mut self, other: &Self) -> Self {
        for kind in Spent::ALL {
            self.add(kind, other.get(kind));
        }
        self
    }

    /// All of it: the task's wall time.
    #[must_use]
    pub fn wall(&self) -> u64 {
        Spent::ALL
            .iter()
            .fold(0, |sum: u64, k| sum.saturating_add(self.get(*k)))
    }
}

/// A program's time, as `kitchn stats time <task>` lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProgramTime {
    /// Its program and first argument (`cargo test`).
    pub program: String,
    /// What it counts as.
    pub kind: Spent,
    /// How many times it ran.
    pub runs: u32,
    /// Seconds it ran, overlaps included.
    pub secs: u64,
}

/// Where one task's time went.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct TimeUse {
    /// Seconds by kind.
    pub totals: Totals,
    /// The programs that ran longest, longest first.
    pub programs: Vec<ProgramTime>,
}

/// What [`classify_time`] reads.
#[derive(Debug, Clone, Default)]
pub struct Inputs<'a> {
    /// The task's `runs.jsonl`.
    pub runs_log: &'a str,
    /// The task's `turns.jsonl`.
    pub turns_log: &'a str,
    /// What it waited on (questions, inspections), in milliseconds since
    /// 1970; an open one ends at `to`.
    pub waits: Vec<(u64, Option<u64>)>,
    /// Its jobs (`kitchn job start`): the commands it ran detached.
    pub jobs: Vec<JobRun>,
    /// The stretch counted, in milliseconds since 1970.
    pub from: u64,
    /// Its end.
    pub to: u64,
}

/// A job a task started, as the timeline counts it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JobRun {
    /// When it started, in milliseconds since 1970.
    pub start: u64,
    /// When it ended (its exit code written), or last wrote to its log.
    pub end: u64,
    /// Its command, words joined by spaces.
    pub command: String,
}

/// A layer of the timeline: what is open over a stretch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Layer {
    Turn,
    Foreground(Spent),
    Background(Spent),
    Waiting,
}

impl Layer {
    /// Its counter's index.
    const fn index(self) -> usize {
        match self {
            Self::Turn => 0,
            Self::Waiting => 1,
            Self::Foreground(k) => 2 + k.slot(),
            Self::Background(k) => 8 + k.slot(),
        }
    }
}

/// How many counters [`Layer::index`] uses.
const LAYERS: usize = 14;

/// The kind of a stretch with these layers open.
fn kind_of(open: &[u32; LAYERS]) -> Spent {
    let on = |l: Layer| open.get(l.index()).is_some_and(|n| *n > 0);
    let commands = [Spent::Test, Spent::Build, Spent::Wait, Spent::Other];
    if let Some(k) = commands.iter().find(|k| on(Layer::Foreground(**k))) {
        return *k;
    }
    if on(Layer::Turn) {
        return Spent::Think;
    }
    if let Some(k) = [Spent::Test, Spent::Build]
        .iter()
        .find(|k| on(Layer::Background(**k)))
    {
        return *k;
    }
    if on(Layer::Waiting) || on(Layer::Background(Spent::Wait)) {
        return Spent::Wait;
    }
    if on(Layer::Background(Spent::Other)) {
        return Spent::Other;
    }
    Spent::Idle
}

/// The turns in a turn log, as stretches. A turn with no stop runs to `to`;
/// a stop with no prompt before it started at the mark before it.
fn turns(log: &str, from: u64, to: u64) -> Vec<(u64, u64)> {
    let mut out = Vec::new();
    let mut open: Option<u64> = None;
    let mut last = from;
    for mark in log
        .lines()
        .filter_map(|l| serde_json::from_str::<TurnMark>(l).ok())
    {
        match mark {
            TurnMark::Prompt { at } => {
                let Some(t) = millis(&at) else { continue };
                open = open.or(Some(t));
                last = t;
            }
            TurnMark::Stop { at } => {
                let Some(t) = millis(&at) else { continue };
                out.push((open.take().unwrap_or(last), t));
                last = t;
            }
        }
    }
    if let Some(start) = open {
        out.push((start, to));
    }
    out
}

/// One command from a run log.
struct Command {
    start: u64,
    end: u64,
    background: bool,
    kind: Spent,
    label: String,
}

/// The commands in a run log, each with its end: a foreground one's end
/// event (none: `to`), a background one's next turn start after it.
fn commands(log: &str, prompts: &[u64], to: u64) -> Vec<Command> {
    let events: Vec<RunEvent> = log
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    let ends: BTreeMap<&str, u64> = events
        .iter()
        .filter_map(|e| match e {
            RunEvent::End { id, at, .. } => Some((id.as_str(), millis(at)?)),
            RunEvent::Start { .. }
            | RunEvent::SubagentStart { .. }
            | RunEvent::SubagentStop { .. }
            | RunEvent::Session { .. } => None,
        })
        .collect();
    events
        .iter()
        .filter_map(|e| match e {
            RunEvent::Start {
                id,
                at,
                command,
                background,
                ..
            } => {
                let start = millis(at)?;
                let end = if *background {
                    prompts.iter().copied().find(|p| *p > start).unwrap_or(to)
                } else {
                    ends.get(id.as_str()).copied().unwrap_or(to)
                };
                let (kind, label) = classify(command);
                Some(Command {
                    start,
                    end,
                    background: *background,
                    kind,
                    label,
                })
            }
            RunEvent::End { .. }
            | RunEvent::SubagentStart { .. }
            | RunEvent::SubagentStop { .. }
            | RunEvent::Session { .. } => None,
        })
        .collect()
}

/// Where the time from `inputs.from` to `inputs.to` went.
#[must_use]
pub fn classify_time(inputs: &Inputs<'_>) -> TimeUse {
    let (from, to) = (inputs.from, inputs.to.max(inputs.from));
    let prompts: Vec<u64> = inputs
        .turns_log
        .lines()
        .filter_map(|l| match serde_json::from_str::<TurnMark>(l).ok()? {
            TurnMark::Prompt { at } => millis(&at),
            TurnMark::Stop { .. } => None,
        })
        .collect();
    let mut commands = commands(inputs.runs_log, &prompts, to);
    // A job counts as a command in the foreground: a cook waiting on its
    // tests with wait-proc spends that time on tests.
    commands.extend(inputs.jobs.iter().map(|j| {
        let (kind, label) = classify(&j.command);
        Command {
            start: j.start,
            end: j.end,
            background: false,
            kind,
            label,
        }
    }));
    let mut stretches: Vec<(u64, u64, Layer)> = turns(inputs.turns_log, from, to)
        .into_iter()
        .map(|(s, e)| (s, e, Layer::Turn))
        .collect();
    stretches.extend(
        inputs
            .waits
            .iter()
            .map(|(s, e)| (*s, e.unwrap_or(to), Layer::Waiting)),
    );
    stretches.extend(commands.iter().map(|c| {
        let layer = if c.background {
            Layer::Background(c.kind)
        } else {
            Layer::Foreground(c.kind)
        };
        (c.start, c.end, layer)
    }));
    // Each stretch opens and closes a layer; walked in time order.
    let mut edges: Vec<(u64, bool, usize)> = Vec::with_capacity(stretches.len() * 2);
    for (s, e, layer) in stretches {
        let (s, e) = (s.clamp(from, to), e.clamp(from, to));
        if s < e {
            edges.push((s, true, layer.index()));
            edges.push((e, false, layer.index()));
        }
    }
    edges.sort_unstable();
    let mut open = [0_u32; LAYERS];
    let mut totals_ms = [0_u64; 6];
    let mut at = from;
    for (t, opens, index) in edges {
        if t > at {
            let slot = kind_of(&open).slot();
            if let Some(sum) = totals_ms.get_mut(slot) {
                *sum = sum.saturating_add(t - at);
            }
            at = t;
        }
        if let Some(n) = open.get_mut(index) {
            *n = if opens {
                n.saturating_add(1)
            } else {
                n.saturating_sub(1)
            };
        }
    }
    if to > at
        && let Some(sum) = totals_ms.get_mut(kind_of(&open).slot())
    {
        *sum = sum.saturating_add(to - at);
    }
    let mut totals = Totals::default();
    for kind in Spent::ALL {
        totals.add(
            kind,
            totals_ms.get(kind.slot()).copied().unwrap_or(0) / 1000,
        );
    }
    TimeUse {
        totals,
        programs: programs(&commands, from, to),
    }
}

/// The programs that ran longest, by program and first argument.
fn programs(commands: &[Command], from: u64, to: u64) -> Vec<ProgramTime> {
    let mut by: BTreeMap<(&str, Spent), (u32, u64)> = BTreeMap::new();
    for c in commands.iter().filter(|c| !c.label.is_empty()) {
        let ms = c
            .end
            .clamp(from, to)
            .saturating_sub(c.start.clamp(from, to));
        let entry = by.entry((c.label.as_str(), c.kind)).or_default();
        entry.0 = entry.0.saturating_add(1);
        entry.1 = entry.1.saturating_add(ms);
    }
    let mut out: Vec<ProgramTime> = by
        .into_iter()
        .map(|((program, kind), (runs, ms))| ProgramTime {
            program: program.to_owned(),
            kind,
            runs,
            secs: ms / 1000,
        })
        .collect();
    out.sort_by(|a, b| b.secs.cmp(&a.secs).then_with(|| a.program.cmp(&b.program)));
    out.truncate(TOP_PROGRAMS);
    out
}

/// A duration, short: `40s`, `41m`, `2h 05m`.
#[must_use]
pub fn duration(secs: u64) -> String {
    let (h, m) = (secs / 3600, secs / 60 % 60);
    match (h, m) {
        (0, 0) => format!("{secs}s"),
        (0, m) => format!("{m}m"),
        (h, m) => format!("{h}h {m:02}m"),
    }
}

/// The board's line: `build 41m · test 52m · think 18m · wait 30m`, each
/// kind of at least a minute; `None` when none is.
#[must_use]
pub fn line(totals: &Totals) -> Option<String> {
    let parts: Vec<String> = Spent::ALL
        .iter()
        .filter(|k| totals.get(**k) >= 60)
        .map(|k| format!("{} {}", k.word(), duration(totals.get(*k))))
        .collect();
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// When a task's record says it ended: its done mark, its release or its
/// pane's close, in milliseconds since 1970.
fn ended_at(meta: &TaskMeta) -> Option<u64> {
    let done = meta.done.as_ref().and_then(|d| millis(&d.at));
    [
        done,
        meta.released_at.as_deref().and_then(millis),
        meta.extra_str("closed_at").as_deref().and_then(millis),
    ]
    .into_iter()
    .flatten()
    .min()
}

/// What `meta` waited on: its questions, and inspections of its work from
/// the run ledger's `entries`.
/// `id`'s jobs: each from its start to when its exit code was written,
/// else to its log's last change (a job still running, or not started by
/// kitchn), else to its start.
fn jobs_of(home: &Home, id: &TaskId) -> Vec<JobRun> {
    let Ok((jobs, _)) = crate::jobs::load_all(home) else {
        return Vec::new();
    };
    let modified = |p: &Path| {
        fs::metadata(p)
            .and_then(|m| m.modified())
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .and_then(|d| u64::try_from(d.as_millis()).ok())
    };
    jobs.into_iter()
        .filter(|j| &j.owner == id)
        .map(|j| {
            let start = j.started.saturating_mul(1000);
            let end = j
                .exit_file
                .as_deref()
                .and_then(modified)
                .or_else(|| modified(&j.log))
                .unwrap_or(start)
                .max(start);
            JobRun {
                start,
                end,
                command: j.command.join(" "),
            }
        })
        .collect()
}

fn waits_of(home: &Home, meta: &TaskMeta, entries: &[RunEntry]) -> Vec<(u64, Option<u64>)> {
    let mut out: Vec<(u64, Option<u64>)> = kitchn_core::questions(home, &meta.id)
        .iter()
        .filter_map(|q| {
            Some((
                millis(&q.asked_at)?,
                q.answered_at.as_deref().and_then(millis),
            ))
        })
        .collect();
    let ends: BTreeMap<&kitchn_core::RunId, u64> = entries
        .iter()
        .filter_map(|e| match e {
            RunEntry::Ended(e) => Some((&e.run, millis(&e.at)?)),
            RunEntry::Started(_) | RunEntry::Failed(_) => None,
        })
        .collect();
    out.extend(entries.iter().filter_map(|e| match e {
        RunEntry::Started(s) if s.inspects.as_ref().is_some_and(|i| i.task() == &meta.id) => {
            Some((millis(&s.at)?, ends.get(&s.run).copied()))
        }
        RunEntry::Started(_) | RunEntry::Ended(_) | RunEntry::Failed(_) => None,
    }));
    out
}

/// Where `meta`'s time went until `now` (milliseconds since 1970), or
/// until it ended. `None` when its hooks logged nothing.
#[must_use]
pub fn of_task(home: &Home, meta: &TaskMeta, entries: &[RunEntry], now: u64) -> Option<TimeUse> {
    let dir = home.task_dir(&meta.id);
    let runs_log = tail(&dir.join("runs.jsonl"));
    let turns_log = tail(&dir.join(TURNS));
    if runs_log.trim().is_empty() && turns_log.trim().is_empty() {
        return None;
    }
    let first = runs_log
        .lines()
        .chain(turns_log.lines())
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter_map(|v| millis(v.get("at")?.as_str()?))
        .min();
    let from = meta
        .created_at
        .as_deref()
        .and_then(millis)
        .or(first)
        .unwrap_or(now);
    let to = ended_at(meta).map_or(now, |end| end.min(now));
    Some(classify_time(&Inputs {
        runs_log: &runs_log,
        turns_log: &turns_log,
        waits: waits_of(home, meta, entries),
        jobs: jobs_of(home, &meta.id),
        from,
        to,
    }))
}

/// Now, in milliseconds since 1970.
#[must_use]
pub fn now_millis() -> u64 {
    crate::util::now_secs().saturating_mul(1000)
}

/// One task's row of `kitchn stats time`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TaskTime {
    /// The task.
    pub task: TaskId,
    /// Where its time went.
    #[serde(flatten)]
    pub time: TimeUse,
}

/// What `kitchn stats time --json` prints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Report {
    /// One row per task.
    pub tasks: Vec<TaskTime>,
    /// All of them together.
    pub total: Totals,
}

/// The table of `kitchn stats time`: one row per task, then the total.
#[must_use]
pub fn table(report: &Report, look: &Look) -> Vec<String> {
    let mut t = Table::default();
    let mut head = vec![Cell::new("TASK")];
    head.extend(
        Spent::ALL
            .iter()
            .map(|k| Cell::new(k.word().to_uppercase()).right()),
    );
    head.push(Cell::new("WALL").right());
    t.row(head);
    let row = |name: String, totals: &Totals| {
        let mut cells = vec![Cell::new(name)];
        cells.extend(Spent::ALL.iter().map(|k| match totals.get(*k) {
            0 => Cell::new("—").right(),
            s => Cell::new(duration(s)).right(),
        }));
        cells.push(Cell::new(duration(totals.wall())).right());
        cells
    };
    for task in &report.tasks {
        t.row(row(task.task.to_string(), &task.time.totals));
    }
    if report.tasks.len() > 1 {
        t.row(row("all".to_owned(), &report.total));
    }
    t.lines(look, 0)
}

/// `kitchn stats time [<task>] [--json]`.
///
/// # Errors
/// When kitchn's home, the task or the run ledger cannot be read.
pub fn run(task: Option<&str>, json: bool) -> Result<()> {
    let home = Home::from_env()?;
    let ledger = kitchn_core::read_runs(&home)?;
    let metas = match task {
        Some(t) => vec![home.load(&TaskId::new(t)?)?],
        None => home
            .task_ids()?
            .iter()
            .filter_map(|id| home.load(id).ok())
            .collect(),
    };
    let now = now_millis();
    let tasks: Vec<TaskTime> = metas
        .iter()
        .filter_map(|m| {
            Some(TaskTime {
                task: m.id.clone(),
                time: of_task(&home, m, &ledger.entries, now)?,
            })
        })
        .collect();
    let total = tasks
        .iter()
        .fold(Totals::default(), |sum, t| sum.plus(&t.time.totals));
    let report = Report { tasks, total };
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }
    if report.tasks.is_empty() {
        println!(
            "no time recorded yet: kitchn counts it from the hooks of the tasks it starts from now on"
        );
        return Ok(());
    }
    for line in table(&report, &Look::stdout()) {
        println!("{line}");
    }
    if let [one] = report.tasks.as_slice() {
        println!();
        for p in &one.time.programs {
            println!(
                "{:<32} {:<5} {:>3}× {}",
                p.program,
                p.kind.word(),
                p.runs,
                duration(p.secs)
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `minute` minutes and `second` seconds after 10:00 on 2026-12-21.
    fn at(minute: u32, second: u32) -> String {
        format!(
            "2026-12-21T{:02}:{:02}:{second:02}.000Z",
            10 + minute / 60,
            minute % 60
        )
    }

    fn ms(minute: u32) -> u64 {
        millis(&at(minute, 0)).unwrap_or_else(|| unreachable!())
    }

    fn start(id: &str, minute: u32, command: &str, background: bool) -> String {
        serde_json::json!({
            "event": "start", "id": id, "at": at(minute, 0), "command": command,
            "background": background,
        })
        .to_string()
    }

    fn end(id: &str, minute: u32) -> String {
        serde_json::json!({"event": "end", "id": id, "at": at(minute, 0)}).to_string()
    }

    /// A turn mark as the hooks write it: its event first.
    fn mark(event: &str, minute: u32) -> String {
        format!(r#"{{"event":"{event}","at":"{}"}}"#, at(minute, 0))
    }

    /// A fixture stream: a turn from 0 to 30 with a 10-minute build
    /// (1–11) and a 12-minute test (15–27), a background test started at
    /// 28 whose end notification opens the turn at 40, a question open
    /// 30–35, then the turn 40–45 and nothing until 60.
    fn fixture() -> (String, String) {
        let runs = [
            start(
                "b",
                1,
                "cd /w && CARGO_BUILD_JOBS=2 cargo build -p kitchn",
                false,
            ),
            end("b", 11),
            start("t", 15, "timeout 900 cargo test -p kitchn", false),
            end("t", 27),
            start("bg", 28, "just check", true),
            end("bg", 28),
        ]
        .join("\n");
        let turns = [
            mark("prompt", 0),
            mark("stop", 30),
            mark("prompt", 40),
            mark("stop", 45),
        ]
        .join("\n");
        (runs, turns)
    }

    #[test]
    fn a_stream_is_split_into_build_test_think_wait_and_idle() {
        let (runs, turns) = fixture();
        let time = classify_time(&Inputs {
            runs_log: &runs,
            turns_log: &turns,
            waits: vec![(ms(30), Some(ms(35)))],
            jobs: Vec::new(),
            from: ms(0),
            to: ms(60),
        });
        assert_eq!(
            time.totals,
            Totals {
                build: 600,
                // 15–27 in the foreground, then the background check from
                // the turn's end at 30 until the turn it woke at 40.
                test: 720 + 600,
                // 0–1, 11–15, 27–28 at the turn's start, 28–30, 40–45.
                think: 60 + 240 + 60 + 120 + 300,
                wait: 0,
                other: 0,
                idle: 900,
            },
            "the question at 30–35 is under the background test"
        );
        assert_eq!(time.totals.wall(), 3600);
        assert_eq!(
            line(&time.totals).as_deref(),
            Some("build 10m · test 22m · think 13m · idle 15m")
        );
        let names: Vec<(&str, Spent, u64)> = time
            .programs
            .iter()
            .map(|p| (p.program.as_str(), p.kind, p.secs))
            .collect();
        assert_eq!(
            names,
            [
                ("cargo test", Spent::Test, 720),
                ("just check", Spent::Test, 720),
                ("cargo build", Spent::Build, 600),
            ]
        );
    }

    #[test]
    fn waits_count_outside_turns_and_polling_counts_as_wait() {
        let runs = [
            start("w", 2, "kitchn wait-proc 4242 --log /tmp/l", false),
            end("w", 12),
            start("s", 12, "while true; do sleep 30; done", false),
            end("s", 14),
        ]
        .join("\n");
        let turns = [mark("prompt", 0), mark("stop", 15)].join("\n");
        let time = classify_time(&Inputs {
            runs_log: &runs,
            turns_log: &turns,
            // An inspection that never ended, and a question still open.
            waits: vec![(ms(15), Some(ms(20))), (ms(25), None)],
            jobs: Vec::new(),
            from: ms(0),
            to: ms(30),
        });
        assert_eq!(
            (
                time.totals.wait,
                time.totals.think,
                time.totals.idle,
                time.totals.wall()
            ),
            (12 * 60 + 5 * 60 + 5 * 60, 3 * 60, 5 * 60, 1800)
        );
    }

    #[test]
    fn a_job_waited_on_with_wait_proc_counts_as_its_tests_not_as_waiting() {
        // The documented workflow: start the tests as a job, wait-proc on it.
        let runs = [
            start(
                "j",
                1,
                "kitchn job start --name t --log l -- cargo test -p acme",
                false,
            ),
            end("j", 1),
            start("w", 2, "kitchn wait-proc 4242 --log l", false),
            end("w", 12),
        ]
        .join("\n");
        let time = classify_time(&Inputs {
            runs_log: &runs,
            turns_log: &format!("{}\n{}\n", mark("prompt", 0), mark("stop", 13)),
            jobs: vec![JobRun {
                start: ms(1),
                end: ms(11),
                command: "env CARGO_BUILD_JOBS=2 cargo test -p acme".into(),
            }],
            from: ms(0),
            to: ms(13),
            ..Inputs::default()
        });
        assert_eq!(time.totals.test, 10 * 60, "{:?}", time.totals);
        assert_eq!(time.totals.wait, 60, "the minute after the job ended");
        assert!(time.programs.iter().any(|p| p.program == "cargo test"));
    }

    #[test]
    fn an_empty_or_broken_stream_is_all_idle_and_reversed_windows_are_empty() {
        let time = classify_time(&Inputs {
            runs_log: "garbage\n{\"event\":\"start\"}\n",
            turns_log: "not json\n",
            waits: Vec::new(),
            jobs: Vec::new(),
            from: ms(0),
            to: ms(10),
        });
        assert_eq!(time.totals.idle, 600);
        assert_eq!(time.totals.wall(), 600);
        assert!(time.programs.is_empty());
        assert_eq!(line(&Totals::default()), None);
        let reversed = classify_time(&Inputs {
            from: ms(10),
            to: ms(0),
            ..Inputs::default()
        });
        assert_eq!(reversed.totals, Totals::default());
    }

    #[test]
    fn an_open_turn_and_an_open_command_run_to_the_end_of_the_window() {
        let runs = start("t", 5, "cargo test", false);
        let turns = [mark("stop", 2), mark("prompt", 4)].join("\n");
        let time = classify_time(&Inputs {
            runs_log: &runs,
            turns_log: &turns,
            waits: Vec::new(),
            jobs: Vec::new(),
            from: ms(0),
            to: ms(10),
        });
        // A stop with no prompt: the turn ran from the window's start.
        assert_eq!(
            (time.totals.think, time.totals.idle, time.totals.test),
            (2 * 60 + 60, 2 * 60, 5 * 60)
        );
    }

    #[test]
    fn commands_are_classified_by_program_and_first_argument() {
        let cases = [
            ("cargo test -p kitchn time_use", Spent::Test, "cargo test"),
            (
                "cargo +nightly -q clippy --all-targets",
                Spent::Build,
                "cargo clippy",
            ),
            (
                "cd /w; RUST_LOG=x timeout 600s just check",
                Spent::Test,
                "just check",
            ),
            ("just fmt", Spent::Build, "just fmt"),
            (
                "bash -lc 'cargo build && cargo nextest run'",
                Spent::Test,
                "cargo nextest",
            ),
            ("sleep 300", Spent::Wait, "sleep 300"),
            (
                "/Users/x/.cargo/bin/kitchn wait acme-1-inspect-1",
                Spent::Wait,
                "kitchn wait",
            ),
            ("kitchn ci --wait 11", Spent::Wait, "kitchn ci"),
            ("kitchn ci 11", Spent::Other, "kitchn ci"),
            ("gh run watch 123", Spent::Wait, "gh run"),
            ("npm run build", Spent::Build, "npm run"),
            ("pnpm test", Spent::Test, "pnpm test"),
            ("python3 -m pytest tests", Spent::Test, "python3 pytest"),
            ("git status", Spent::Other, "git status"),
            ("rg -n foo src", Spent::Other, "rg foo"),
        ];
        for (command, kind, label) in cases {
            assert_eq!(classify(command), (kind, label.to_owned()), "{command}");
        }
        assert_eq!(classify(""), (Spent::Other, String::new()));
        assert_eq!(classify("X=1"), (Spent::Other, String::new()));
    }

    #[test]
    fn only_the_program_and_first_argument_are_kept_without_secrets() {
        let token = crate::util::fake_github_token();
        let (_, label) = classify(&format!("curl {token} -H 'Authorization: x'"));
        assert!(!label.contains(&token), "{label}");
        assert!(label.starts_with("curl "), "{label}");
        let (_, long) = classify(&format!("{} {}", "p".repeat(50), "a".repeat(50)));
        assert_eq!(long.chars().count(), WORD_CHARS * 2 + 1);
    }

    #[test]
    fn durations_are_short() {
        assert_eq!(duration(0), "0s");
        assert_eq!(duration(59), "59s");
        assert_eq!(duration(41 * 60 + 30), "41m");
        assert_eq!(duration(2 * 3600 + 5 * 60), "2h 05m");
    }

    #[test]
    fn the_turn_log_is_appended_to_and_capped() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let id = TaskId::new("acme-1").unwrap_or_else(|e| unreachable!("{e}"));
        let dir = home.task_dir(&id);
        fs::create_dir_all(&dir).unwrap_or_else(|e| unreachable!("{e}"));
        log_turn(&home, &id, &TurnMark::Prompt { at: at(0, 0) });
        log_turn(&home, &id, &TurnMark::Stop { at: at(1, 0) });
        let text = fs::read_to_string(dir.join(TURNS)).unwrap_or_default();
        assert_eq!(
            text,
            format!("{}\n{}\n", mark("prompt", 0), mark("stop", 1))
        );
        let full = format!(
            "{}\n",
            "x".repeat(usize::try_from(TURN_LOG_CAP).unwrap_or(0))
        );
        fs::write(dir.join(TURNS), &full).unwrap_or_else(|e| unreachable!("{e}"));
        log_turn(&home, &id, &TurnMark::Prompt { at: at(2, 0) });
        log_turn(&home, &id, &TurnMark::Stop { at: at(3, 0) });
        assert_eq!(
            fs::read_to_string(dir.join(TURNS)).unwrap_or_default(),
            full,
            "full: no turn starts, and a stop with none open is dropped"
        );
        // A turn that started just before the cap still gets its stop.
        let open = format!("{full}{}\n", mark("prompt", 4));
        fs::write(dir.join(TURNS), &open).unwrap_or_else(|e| unreachable!("{e}"));
        log_turn(&home, &id, &TurnMark::Stop { at: at(5, 0) });
        log_turn(&home, &id, &TurnMark::Stop { at: at(6, 0) });
        assert_eq!(
            fs::read_to_string(dir.join(TURNS)).unwrap_or_default(),
            format!("{open}{}\n", mark("stop", 5)),
            "closed once"
        );
    }

    #[test]
    fn a_task_is_counted_from_its_start_to_its_done_mark_with_its_questions_and_inspections() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let meta: TaskMeta = serde_json::from_value(serde_json::json!({
            "id": "acme-1", "role": "cook", "repo": "o/r", "root": "/r", "agent": "claude",
            "created_at": at(0, 0),
            "done": {"at": at(30, 0), "why": "finished"},
        }))
        .unwrap_or_else(|e| unreachable!("{e}"));
        home.save(&meta).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            of_task(&home, &meta, &[], ms(59)),
            None,
            "no hooks, no time"
        );
        let dir = home.task_dir(&meta.id);
        fs::write(
            dir.join(TURNS),
            [mark("prompt", 0), mark("stop", 10)].join("\n"),
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        let ledger = kitchn_core::parse_runs(&format!(
            "{}\n{}\n",
            serde_json::json!({"event":"started","at":at(10, 0),"run":"acme-1-inspect-1#2","role":"inspector","agent":"codex","inspects":"acme-1#1"}),
            serde_json::json!({"event":"ended","at":at(20, 0),"run":"acme-1-inspect-1#2","agent":"codex","exit":0}),
        ));
        let time = of_task(&home, &meta, &ledger.entries, ms(59))
            .unwrap_or_else(|| unreachable!("logged"));
        assert_eq!(
            (time.totals.think, time.totals.wait, time.totals.idle),
            (600, 600, 600),
            "counted to the done mark at 30, not to now"
        );
    }

    #[test]
    fn the_table_has_a_row_per_task_and_a_total() {
        let one = Totals {
            build: 600,
            think: 120,
            ..Totals::default()
        };
        let report = Report {
            tasks: vec![
                TaskTime {
                    task: TaskId::new("acme-1").unwrap_or_else(|e| unreachable!("{e}")),
                    time: TimeUse {
                        totals: one,
                        programs: Vec::new(),
                    },
                },
                TaskTime {
                    task: TaskId::new("acme-2").unwrap_or_else(|e| unreachable!("{e}")),
                    time: TimeUse {
                        totals: one,
                        programs: Vec::new(),
                    },
                },
            ],
            total: one.plus(&one),
        };
        let lines = table(&report, &Look::plain("2026-12-21T12:00:00Z", "/home/dana"));
        assert_eq!(lines.len(), 4, "{lines:#?}");
        let all = lines.last().cloned().unwrap_or_default();
        assert!(
            all.starts_with("all") && all.contains("20m") && all.ends_with("24m"),
            "{all}"
        );
        let json = serde_json::to_value(&report).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(json["total"]["build"], serde_json::json!(1200));
        assert_eq!(json["tasks"][0]["totals"]["think"], serde_json::json!(120));
    }
}
