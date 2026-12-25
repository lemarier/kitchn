//! `kitchn headless`: runs one read-only, non-interactive worker (expediter,
//! commis, inspector) inside its Rex pane. It reports the worker's state to
//! Rex (OSC 7501), so the tab gets Rex's spinner, done marker and
//! notification like an agent's; the pane shows one line per step and the
//! result when done. The agent's raw output goes to `agent.log` next to the
//! exit file.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use kitchn_core::{Agent, Role, RunId, TaskMeta};

/// What one headless run needs; the order of `kitchn headless`'s arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    /// Which agent.
    pub agent: Agent,
    /// Its run in the house's run ledger (`--run`); `None`: not noted.
    pub id: Option<RunId>,
    /// The checkout it reads.
    pub worktree: PathBuf,
    /// Where its final message goes.
    pub out: PathBuf,
    /// The brief.
    pub prompt: String,
    /// Where the exit code goes; `agent.log` sits beside it.
    pub exit_file: PathBuf,
    /// The agent's program.
    pub bin: String,
    /// The pane's label.
    pub label: String,
    /// How many subagents the agent may run at once.
    pub subagent_cap: u8,
    /// What a Claude run may spend (`--max-budget-usd`); none: no cap.
    pub budget: Option<kitchn_core::UsdBudget>,
    /// Extra agent arguments, such as `--model x`.
    pub extra: Vec<String>,
}

impl Run {
    /// The arguments that start this run: `kitchn headless <these>`.
    #[must_use]
    pub fn to_args(&self) -> Vec<String> {
        let mut args = vec!["headless".to_owned()];
        if let Some(run) = &self.id {
            args.extend(["--run".to_owned(), run.to_string()]);
        }
        args.extend(["--subagent-cap".to_owned(), self.subagent_cap.to_string()]);
        if let Some(budget) = &self.budget {
            args.extend(["--max-budget-usd".to_owned(), budget.as_str().to_owned()]);
        }
        args.extend([
            self.agent.to_string(),
            self.worktree.display().to_string(),
            self.out.display().to_string(),
            self.prompt.clone(),
            self.exit_file.display().to_string(),
            self.bin.clone(),
            self.label.clone(),
        ]);
        args.extend(self.extra.iter().cloned());
        args
    }

    fn log(&self) -> PathBuf {
        self.exit_file
            .parent()
            .map_or_else(|| PathBuf::from("agent.log"), |d| d.join("agent.log"))
    }

    /// The agent's raw JSON events (Claude's `stream-json`, Codex's
    /// `--json`), beside the log.
    fn jsonl(&self) -> PathBuf {
        PathBuf::from(format!("{}.jsonl", self.log().display()))
    }
}

/// Text Codex prints when it cannot run the brief at all: out of credits,
/// rate limited, or a model it does not serve.
const CODEX_UNAVAILABLE: [&str; 10] = [
    "usage limit",
    "rate limit",
    "ratelimit",
    "quota",
    "credits",
    "429",
    "insufficient",
    "exceeded your",
    "model_not_found",
    "not supported when using codex",
];

/// Whether Codex's log says it could not run (so Claude runs it instead).
#[must_use]
pub fn codex_unavailable(log: &str) -> bool {
    let log = log.to_ascii_lowercase();
    CODEX_UNAVAILABLE.iter().any(|p| log.contains(p))
}

/// Who runs a failed Codex run again, by its task's record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Allowance {
    /// A role kitchn does not retry: Claude takes over in the same run
    /// when Codex cannot run, as it always did.
    TakeOver,
    /// A cook or an inspection: Claude takes over too, except for a model
    /// Codex was told to use, which kitchn retries once itself without it
    /// ([`crate::incident`]).
    Retried,
    /// The run is its task's one retry: nothing more runs after it.
    Spent,
}

impl Allowance {
    /// The allowance of the task whose record is `meta`; a run without
    /// one takes over as before.
    #[must_use]
    pub fn of(meta: Option<&TaskMeta>) -> Self {
        let Some(meta) = meta else {
            return Self::TakeOver;
        };
        if meta.extra_str(crate::incident::RETRY_OF).is_some() {
            return Self::Spent;
        }
        match meta.role {
            Role::Cook | Role::Inspector => Self::Retried,
            Role::Expediter | Role::Commis | Role::Gardener | Role::Drafter => Self::TakeOver,
        }
    }
}

/// Whether a Codex run that failed with `log` runs with Claude instead,
/// read from what Codex said itself (not the `prompt` it echoed): when
/// Codex could not run at all and the run's `allowance` lets it. `extra`
/// holds the agent's arguments, where `--model` or `-m` names a model it
/// was told to use.
#[must_use]
pub fn falls_back(log: &str, prompt: &str, extra: &[String], allowance: Allowance) -> bool {
    let own = crate::cause::own(log, prompt).join("\n");
    if !codex_unavailable(&own) {
        return false;
    }
    let chose_model = extra.iter().any(|a| a == "--model" || a == "-m");
    match allowance {
        Allowance::TakeOver => true,
        Allowance::Retried => {
            !(chose_model && crate::cause::read(&own, "").kind == crate::cause::CauseKind::Model)
        }
        Allowance::Spent => false,
    }
}

/// The record of the task `run` belongs to, beside its exit file.
fn task_of(run: &Run) -> Option<TaskMeta> {
    let dir = run.exit_file.parent()?;
    serde_json::from_str(&fs::read_to_string(dir.join("meta.json")).ok()?).ok()
}

/// The verdict word of a review or an inspection, from the first line that
/// starts with `Verdict:` (any case); a line that only mentions a verdict,
/// such as a subject named `…-sound-verdict`, is not one.
#[must_use]
pub fn verdict_word(result: &str) -> Option<&'static str> {
    let value = result.lines().find_map(|l| {
        let (key, value) = l.trim_start().split_once(':')?;
        key.eq_ignore_ascii_case("verdict").then_some(value)
    })?;
    let value = value.to_ascii_lowercase();
    ["changes-requested", "approve", "blocked", "sound", "revise"]
        .into_iter()
        .find(|w| value.contains(w))
}

/// One step of Claude's `stream-json` output as a short line, if it is one:
/// a tool call with its main argument, or the first line of a message.
#[must_use]
pub fn step_line(json: &str) -> Vec<String> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(json) else {
        return Vec::new();
    };
    if v.get("type").and_then(serde_json::Value::as_str) != Some("assistant") {
        return Vec::new();
    }
    let short = |s: &str| -> String { s.replace('\n', " ").chars().take(140).collect() };
    v.pointer("/message/content")
        .and_then(serde_json::Value::as_array)
        .map_or_default(|items| {
            items
                .iter()
                .filter_map(
                    |c| match c.get("type").and_then(serde_json::Value::as_str) {
                        Some("tool_use") => {
                            let name = c.get("name").and_then(serde_json::Value::as_str)?;
                            let input = c.get("input");
                            let arg = ["file_path", "pattern", "command", "url", "description"]
                                .iter()
                                .find_map(|k| input?.get(*k)?.as_str())
                                .unwrap_or_default();
                            Some(format!("{name} {}", short(arg)))
                        }
                        Some("text") => {
                            let text = c.get("text").and_then(serde_json::Value::as_str)?;
                            Some(short(text.lines().next().unwrap_or_default()))
                        }
                        _ => None,
                    },
                )
                .collect()
        })
}

/// The final result in Claude's `stream-json` output: the last `result` record's text.
#[must_use]
pub fn final_result(jsonl: &str) -> String {
    jsonl
        .lines()
        .rev()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .find(|v| v.get("type").and_then(serde_json::Value::as_str) == Some("result"))
        .and_then(|v| v.get("result")?.as_str().map(str::to_owned))
        .unwrap_or_default()
}

/// The tokens Claude reported for a run, from the last `result` record:
/// its `modelUsage` added up over the models, which counts the run's
/// subagents too, else its `usage`, which counts the main agent only.
/// `None` when it reported neither; nothing is estimated.
#[must_use]
pub fn claude_usage(jsonl: &str) -> Option<kitchn_core::Usage> {
    let result = jsonl
        .lines()
        .rev()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .find(|v| v.get("type").and_then(serde_json::Value::as_str) == Some("result"))?;
    let by_model = result
        .get("modelUsage")
        .and_then(serde_json::Value::as_object)
        .and_then(|models| {
            models
                .values()
                .map(|m| {
                    let tokens = |k: &str| m.get(k).and_then(serde_json::Value::as_u64);
                    Some(kitchn_core::Usage {
                        input_tokens: tokens("inputTokens")?,
                        output_tokens: tokens("outputTokens")?,
                        cache_read_tokens: tokens("cacheReadInputTokens").unwrap_or(0),
                        cache_write_tokens: tokens("cacheCreationInputTokens").unwrap_or(0),
                    })
                })
                .collect::<Option<Vec<_>>>()?
                .into_iter()
                .reduce(kitchn_core::Usage::plus)
        });
    by_model.or_else(|| {
        let usage = result.get("usage")?;
        let tokens = |k: &str| usage.get(k).and_then(serde_json::Value::as_u64);
        Some(kitchn_core::Usage {
            input_tokens: tokens("input_tokens")?,
            output_tokens: tokens("output_tokens")?,
            cache_read_tokens: tokens("cache_read_input_tokens").unwrap_or(0),
            cache_write_tokens: tokens("cache_creation_input_tokens").unwrap_or(0),
        })
    })
}

/// The tokens Codex reported for a run in its `--json` events: every
/// `turn.completed` record's `usage`, added up. Codex counts cached input
/// inside `input_tokens`; here it is apart, as a cache read. `None` when it
/// reported none; nothing is estimated.
#[must_use]
pub fn codex_usage(jsonl: &str) -> Option<kitchn_core::Usage> {
    jsonl
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter(|v| v.get("type").and_then(serde_json::Value::as_str) == Some("turn.completed"))
        .filter_map(|v| {
            let usage = v.get("usage")?;
            let tokens = |k: &str| usage.get(k).and_then(serde_json::Value::as_u64);
            let input = tokens("input_tokens")?;
            let cached = tokens("cached_input_tokens").unwrap_or(0).min(input);
            Some(kitchn_core::Usage {
                input_tokens: input - cached,
                output_tokens: tokens("output_tokens")?,
                cache_read_tokens: cached,
                cache_write_tokens: 0,
            })
        })
        .reduce(kitchn_core::Usage::plus)
}

/// One of Codex's `--json` events as a short line, if it is a step: a
/// command it ran, or the first line of a message.
#[must_use]
pub fn codex_step_line(json: &str) -> Vec<String> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(json) else {
        return Vec::new();
    };
    if v.get("type").and_then(serde_json::Value::as_str) != Some("item.completed") {
        return Vec::new();
    }
    let item = v.get("item");
    let field = |k: &str| {
        item.and_then(|i| i.get(k))
            .and_then(serde_json::Value::as_str)
    };
    let short = |s: &str| -> String { s.replace('\n', " ").chars().take(140).collect() };
    match field("type") {
        Some("command_execution") => vec![format!(
            "Bash {}",
            short(field("command").unwrap_or_default())
        )],
        Some("agent_message" | "reasoning") => field("text")
            .and_then(|t| t.lines().find(|l| !l.trim().is_empty()))
            .map_or_default(|l| vec![short(l)]),
        Some(other) => vec![other.replace('_', " ")],
        None => Vec::new(),
    }
}

/// The value of `--model` in an agent's arguments.
fn model_in(args: &[String]) -> Option<String> {
    args.iter()
        .position(|a| a == "--model")
        .and_then(|i| args.get(i + 1))
        .cloned()
}

/// The model Claude runs when it takes over a Codex run: kitchn's choice
/// for the run's station on Claude (the owner's setting when it names a
/// Claude model, else kitchn's default); the drafter's own model for an
/// issue drafter; none when the run's task is not known.
fn fallback_model(home: &kitchn_core::Home, run: &Run) -> Option<String> {
    let meta = home.load(run.id.as_ref()?.task()).ok()?;
    let Some(post) = kitchn_core::Post::of_role(meta.role) else {
        return Some(crate::issue::DRAFTER_MODEL.to_owned());
    };
    crate::launch::project_config(home, &meta.root).map_or_else(
        |_| Some(post.default_model(Agent::Claude).to_owned()),
        |c| c.worker(post, Some(Agent::Claude), None, Agent::Claude).1,
    )
}

/// The run ledger's line for a headless run that ended with `code`, run by
/// `agent` with `model`; `None` for a run not noted in the ledger.
fn ended(
    run: &Run,
    home: &kitchn_core::Home,
    code: i32,
    (agent, model): (Agent, Option<String>),
) -> Option<kitchn_core::RunEnded> {
    let id = run.id.clone()?;
    let judged = home.load(id.task()).is_ok_and(|m| {
        matches!(
            m.role,
            kitchn_core::Role::Inspector | kitchn_core::Role::Expediter
        )
    });
    let result = fs::read_to_string(&run.out).unwrap_or_default();
    let verdict = verdict_word(&result)
        .filter(|_| judged && code == 0)
        .and_then(|w| w.parse::<kitchn_core::Verdict>().ok());
    let events = fs::read_to_string(run.jsonl()).unwrap_or_default();
    let usage = match agent {
        Agent::Claude => claude_usage(&events),
        Agent::Codex => codex_usage(&events),
    };
    Some(kitchn_core::RunEnded {
        at: crate::util::now_utc(),
        run: id,
        agent,
        model,
        exit: code,
        usage,
        findings: verdict.map(|_| kitchn_core::Findings::parse(&result)),
        verdict,
    })
}

/// Notes the run's end in the house's run ledger. Best effort: the result
/// stands whether or not the ledger takes the line.
pub(crate) fn note_ended(run: &Run, code: i32, ran: (Agent, Option<String>)) {
    let Ok(home) = kitchn_core::Home::from_env() else {
        return;
    };
    if let Some(entry) = ended(run, &home, code, ran)
        && let Err(e) = kitchn_core::record_run(&home, &kitchn_core::RunEntry::Ended(entry))
    {
        eprintln!("kitchn: this run's end is not in the run ledger: {e:#}");
    }
}

/// Base64 (standard alphabet, padded), for the OSC 7501 message field.
#[must_use]
pub fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk.first().copied().unwrap_or(0),
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for (i, shift) in [18u32, 12, 6, 0].into_iter().enumerate() {
            if i <= chunk.len() {
                let idx = usize::try_from((n >> shift) & 63).unwrap_or(0);
                out.push(char::from(ALPHABET.get(idx).copied().unwrap_or(b'A')));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// The app Rex knows `agent` by: the name the agent reports itself, so a
/// pane whose runner stands in front of the agent shows the agent's icon.
const fn app_of(agent: Agent) -> &'static str {
    match agent {
        Agent::Claude => "claude-code",
        Agent::Codex => "codex",
    }
}

/// Reports a run's state to Rex as the agent running it.
pub fn agent_status(agent: Agent, state: &str, msg: &str) {
    report(app_of(agent), state, msg);
}

/// One OSC 7501 report under kitchn's record id. Each report replaces the
/// last, so it always carries the app and the message.
fn report(app: &str, state: &str, msg: &str) {
    print!("{}", osc_status(app, state, msg));
    let _ = std::io::stdout().flush();
}

fn osc_status(app: &str, state: &str, msg: &str) -> String {
    format!(
        "\x1b]7501;state={state}:id=kitchn:app={app}:msg={}\x1b\\",
        base64(msg.as_bytes())
    )
}

/// A started agent: the process, its step lines as they come, and the
/// thread that copies its events.
struct Started {
    child: Child,
    steps: Receiver<String>,
    reader: std::thread::JoinHandle<()>,
    jsonl: PathBuf,
}

/// Copies an agent's JSON events to `raw`, and their steps (by `steps_of`)
/// to `steps_path` and the channel, all with secrets taken out; Claude's rate limits go to kitchn's
/// usage readings, as `claude -p` draws no status line.
fn read_events(
    out: std::process::ChildStdout,
    raw: &Path,
    steps_path: &Path,
    agent: Agent,
) -> (Receiver<String>, std::thread::JoinHandle<()>) {
    let (tx, rx) = mpsc::channel();
    let raw = raw.to_path_buf();
    let steps_path = steps_path.to_path_buf();
    let reader = std::thread::spawn(move || {
        let mut raw = kitchn_core::private::create(&raw).ok();
        let mut steps = kitchn_core::private::options()
            .append(true)
            .open(&steps_path)
            .ok();
        let home = kitchn_core::Home::from_env().ok();
        for line in BufReader::new(out).lines().map_while(Result::ok) {
            if let Some(f) = raw.as_mut() {
                let _ = writeln!(f, "{}", kitchn_core::redact(&line));
            }
            let lines = match agent {
                Agent::Claude => {
                    if let Some(home) = &home {
                        crate::usage::note_claude_stream(home, &line);
                    }
                    step_line(&line)
                }
                Agent::Codex => codex_step_line(&line),
            };
            for step in lines {
                let step = kitchn_core::redact(&step).into_owned();
                if let Some(f) = steps.as_mut() {
                    let _ = writeln!(f, "{step}");
                }
                // The watcher gone, the events are still copied.
                let _ = tx.send(step);
            }
        }
    });
    (rx, reader)
}

/// A headless Claude run's arguments; its prompt comes on stdin: print mode, plan
/// permissions, streamed events, and kitchn's quiet settings (the owner's
/// suggestion plugins off), then `budget`'s flags and `extra`. The run it
/// falls back to from Codex takes the same.
fn claude_args(budget: impl IntoIterator<Item = String>, extra: &[String]) -> Vec<String> {
    let quiet = serde_json::Value::Object(crate::launch::quiet_settings()).to_string();
    [
        "-p",
        "--permission-mode",
        "plan",
        "--output-format",
        "stream-json",
        "--verbose",
        "--settings",
    ]
    .map(String::from)
    .into_iter()
    .chain([quiet])
    .chain(budget)
    .chain(extra.iter().cloned())
    .collect()
}

/// The agent's standard input: its brief, read from a private file beside
/// the log. As an argument, Linux would refuse one over 128 KiB.
fn brief_input(run: &Run) -> Result<fs::File> {
    let path = run.log().with_file_name("prompt.md");
    kitchn_core::private::write(&path, &run.prompt)
        .with_context(|| format!("writing {}", path.display()))?;
    fs::File::open(&path).with_context(|| format!("opening {}", path.display()))
}

fn start(run: &Run, agent: Agent, bin: &str, extra: &[String]) -> Result<Started> {
    let brief = brief_input(run)?;
    let log_path = run.log();
    let log = kitchn_core::private::create(&log_path)
        .with_context(|| format!("creating {}", log_path.display()))?;
    let jsonl = run.jsonl();
    let (cap_var, cap) = crate::launch::subagent_env(run.subagent_cap);
    let budget = run
        .budget
        .iter()
        .flat_map(|b| ["--max-budget-usd".to_owned(), b.as_str().to_owned()]);
    let mut child = match agent {
        Agent::Codex => Command::new(bin)
            .args(["exec", "-s", "read-only", "--json"])
            .args(crate::launch::codex_cap_args(run.subagent_cap))
            .args(extra)
            .arg("-C")
            .arg(&run.worktree)
            .arg("-o")
            .arg(&run.out)
            .arg("-")
            .stdin(brief)
            .stdout(Stdio::piped())
            .stderr(log)
            .spawn(),
        Agent::Claude => Command::new(bin)
            .args(claude_args(budget, extra))
            .env(&cap_var, &cap)
            .current_dir(&run.worktree)
            .stdin(brief)
            .stdout(Stdio::piped())
            .stderr(log)
            .spawn(),
    }
    .with_context(|| format!("starting {bin}"))?;
    let stdout = child.stdout.take().context("no output from the agent")?;
    let (steps, reader) = read_events(stdout, &jsonl, &log_path, agent);
    Ok(Started {
        child,
        steps,
        reader,
        jsonl,
    })
}

fn columns() -> usize {
    crossterm::terminal::size().map_or(100, |(c, _)| usize::from(c))
}

/// Waits for the agent, showing each step and a spinner line. Returns its
/// exit code once the agent has exited and its events are copied (or
/// [`READER_GRACE`] has passed: a child that kept its output open).
fn watch(started: &mut Started, began: Instant, how: Watch) -> Result<i32> {
    const SPIN: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
    let cols = columns();
    let mut tick = 0usize;
    let mut last_step = String::new();
    loop {
        while let Ok(step) = started.steps.try_recv() {
            let shown: String = step.chars().take(cols.saturating_sub(3)).collect();
            if how.show {
                print!("\r\x1b[K\x1b[2m· \x1b[0m{shown}\n");
            }
            last_step = step;
        }
        if let Some(code) = started.child.try_wait()? {
            let waited = Instant::now();
            while !started.reader.is_finished() && waited.elapsed() < READER_GRACE {
                std::thread::sleep(Duration::from_millis(50));
            }
            while let Ok(step) = started.steps.try_recv() {
                if how.show {
                    print!("\r\x1b[K\x1b[2m· \x1b[0m{step}\n");
                }
            }
            return Ok(code.code().unwrap_or(1));
        }
        if how.until.is_some_and(|u| Instant::now() >= u) {
            crate::bounded::stop(&mut started.child);
            bail!("the agent was stopped: out of time");
        }
        if !how.show {
            std::thread::sleep(Duration::from_millis(500));
            continue;
        }
        let t = began.elapsed().as_secs();
        let line = format!(
            "{} working {}m{:02}s  {last_step}",
            SPIN.get(tick % SPIN.len()).copied().unwrap_or('·'),
            t / 60,
            t % 60
        );
        print!(
            "\r\x1b[K{}",
            line.chars()
                .take(cols.saturating_sub(1))
                .collect::<String>()
        );
        let _ = std::io::stdout().flush();
        tick = tick.wrapping_add(1);
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// How long the events of an agent that exited may take to be copied.
const READER_GRACE: Duration = Duration::from_secs(2);

/// How a run is waited for.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Watch {
    /// Its steps and a spinner on stdout, and its state for the pane.
    pub(crate) show: bool,
    /// When it is stopped if it still runs.
    pub(crate) until: Option<Instant>,
}

/// Runs the agent to the end; returns its exit code, and the agent and
/// model that ran it.
///
/// # Errors
/// When it cannot start, its files cannot be written, or it was stopped at
/// `how`'s deadline.
pub(crate) fn run_agent(
    run: &Run,
    began: Instant,
    how: Watch,
) -> Result<(i32, (Agent, Option<String>))> {
    let mut started = start(run, run.agent, &run.bin, &run.extra)?;
    let mut code = watch(&mut started, began, how)?;
    let mut ran = (run.agent, model_in(&run.extra));
    let said = || {
        [run.log(), run.jsonl()]
            .iter()
            .map(|p| fs::read_to_string(p).unwrap_or_default())
            .collect::<Vec<_>>()
            .join("\n")
    };
    if run.agent == Agent::Codex
        && code != 0
        && falls_back(
            &said(),
            &run.prompt,
            &run.extra,
            Allowance::of(task_of(run).as_ref()),
        )
        && let Ok(claude) = crate::launch::agent_bin(Agent::Claude)
    {
        if how.show {
            print!(
                "\r\x1b[K\x1b[33mCodex cannot run this (out of credits, rate limited or model unavailable); running it with Claude instead.\x1b[0m\n\n"
            );
        }
        if let Some(dir) = run.exit_file.parent() {
            kitchn_core::private::write(dir.join("agent.used"), "claude\n")
                .context("writing agent.used")?;
        }
        let model = kitchn_core::Home::from_env()
            .ok()
            .and_then(|home| fallback_model(&home, run));
        if how.show {
            agent_status(
                Agent::Claude,
                "working",
                &format!("{} → claude: working", run.label),
            );
        }
        started = start(
            run,
            Agent::Claude,
            &claude,
            &crate::launch::model_args(model.clone()),
        )?;
        ran = (Agent::Claude, model);
        code = watch(&mut started, began, how)?;
    }
    if ran.0 == Agent::Claude {
        let result = final_result(&fs::read_to_string(&started.jsonl).unwrap_or_default());
        kitchn_core::private::write(&run.out, kitchn_core::redact(&result).as_bytes())
            .with_context(|| format!("writing {}", run.out.display()))?;
    }
    Ok((code, ran))
}

/// `kitchn headless`.
///
/// # Errors
/// When the agent cannot start or its files cannot be written.
pub fn main(run: &Run) -> Result<()> {
    // Its end is recorded and told to the sous-chef whoever watches it.
    crate::pipe::outlive_reader();
    agent_status(run.agent, "working", &format!("{}: working", run.label));
    println!(
        "\x1b[1m{}\x1b[0m  {}\n\x1b[2mraw output: {}\x1b[0m\n",
        run.label,
        run.agent,
        run.log().display()
    );
    let began = Instant::now();
    let how = Watch {
        show: true,
        until: None,
    };
    let (code, ran) = match run_agent(run, began, how) {
        Ok(done) => done,
        Err(e) => {
            // A run that never ran still ends, with its failure.
            note_ended(run, 1, (run.agent, model_in(&run.extra)));
            let _ = kitchn_core::private::write(&run.exit_file, "1\n");
            agent_status(
                run.agent,
                "error",
                &format!("{}: failed to start", run.label),
            );
            if let Some(meta) = task_of(run) {
                let why = format!("it could not start: {e:#}");
                crate::run_notice::tell(run, &meta, &crate::run_notice::Outcome::Failed(why));
            }
            return Err(e);
        }
    };
    // Before the exit code: once it is written the task reads finished, and
    // its run is in the ledger by then.
    let ran_by = ran.0;
    note_ended(run, code, ran);
    kitchn_core::private::write(&run.exit_file, format!("{code}\n"))
        .context("writing the exit code")?;
    print!("\r\x1b[K");
    let result = fs::read_to_string(&run.out).unwrap_or_default();
    let t = began.elapsed().as_secs();
    // The sous-chef is told last: what the pane shows is read for the
    // cause of a failure once the exit code is written.
    let tell = |outcome: &crate::run_notice::Outcome<'_>| {
        if let Some(meta) = task_of(run) {
            crate::run_notice::tell(run, &meta, outcome);
        }
    };
    if code == 0 && !result.trim().is_empty() {
        let word = verdict_word(&result).unwrap_or("finished");
        agent_status(ran_by, "done", &format!("{}: {word}", run.label));
        println!(
            "\x1b[32m✓ done\x1b[0m in {}m{:02}s  \x1b[2m{}\x1b[0m\n\n{result}",
            t / 60,
            t % 60,
            run.out.display()
        );
        tell(&crate::run_notice::Outcome::Done {
            out: &run.out,
            verdict: verdict_word(&result),
        });
        Ok(())
    } else {
        agent_status(
            ran_by,
            "error",
            &format!("{}: failed (exit {code})", run.label),
        );
        println!(
            "\x1b[31m✗ failed\x1b[0m (exit {code}) after {}m{:02}s. Last output:\n",
            t / 60,
            t % 60
        );
        let mut log = fs::read_to_string(run.log()).unwrap_or_default();
        if log.trim().is_empty() {
            log = fs::read_to_string(run.jsonl()).unwrap_or_default();
        }
        let lines: Vec<&str> = log.lines().collect();
        for l in lines.iter().skip(lines.len().saturating_sub(30)) {
            println!("{l}");
        }
        tell(&crate::run_notice::Outcome::Failed(
            crate::run_notice::reason(code, &log),
        ));
        Err(crate::util::Exit(u8::try_from(code.clamp(1, 255)).unwrap_or(1)).into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_headless_claude_run_starts_quiet() {
        let args = claude_args(
            ["--max-budget-usd".to_owned(), "2".to_owned()],
            &["--model".into(), "opus".into()],
        );
        let settings = args
            .iter()
            .position(|a| a == "--settings")
            .and_then(|i| args.get(i + 1))
            .and_then(|j| serde_json::from_str::<serde_json::Value>(j).ok())
            .unwrap_or_default();
        assert_eq!(settings.get("promptSuggestionEnabled"), Some(&false.into()));
        assert_eq!(
            settings.pointer("/enabledPlugins/next-steps@claude-community"),
            Some(&false.into())
        );
        // No hooks or status line: a print-mode run has no tab for them.
        assert!(settings.get("hooks").is_none() && settings.get("statusLine").is_none());
        assert_eq!(args.first().map(String::as_str), Some("-p"));
        assert_eq!(
            args.get(args.len().saturating_sub(2)).map(String::as_str),
            Some("--model")
        );
        // Its budget stays with it, after the settings.
        let at = |w: &str| args.iter().position(|a| a == w);
        assert!(
            at("--settings") < at("--max-budget-usd") && at("--max-budget-usd") < at("--model")
        );
    }

    #[test]
    fn a_run_reports_as_the_agent_it_runs() {
        let codex = osc_status(app_of(Agent::Codex), "working", "x");
        assert!(codex.contains(":id=kitchn:app=codex:"), "{codex}");
        let claude = osc_status(app_of(Agent::Claude), "done", "x");
        assert!(claude.contains(":app=claude-code:"), "{claude}");
    }

    #[test]
    fn base64_matches_the_standard_alphabet_and_padding() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64("review: ✓".as_bytes()), "cmV2aWV3OiDinJM=");
    }

    #[test]
    fn verdict_word_reads_the_verdict_line_only() {
        assert_eq!(
            verdict_word("Head: abc\nVerdict: changes-requested\n"),
            Some("changes-requested")
        );
        assert_eq!(verdict_word("verdict: Sound"), Some("sound"));
        assert_eq!(verdict_word("I approve of nothing here"), None);
        // A subject whose name holds a verdict word is not the verdict.
        assert_eq!(
            verdict_word("Subject: acme-sound-verdict\nVerdict: revise\n"),
            Some("revise")
        );
        assert_eq!(verdict_word("The verdict: sound, I think"), None);
        assert_eq!(
            verdict_word("  **Verdict**: approve"),
            None,
            "not the field"
        );
    }

    #[test]
    fn step_lines_come_from_tool_calls_and_text() {
        let tool = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Read","input":{"file_path":"src/main.rs"}},{"type":"text","text":"Looking at main\nmore"}]}}"#;
        assert_eq!(step_line(tool), ["Read src/main.rs", "Looking at main"]);
        assert_eq!(step_line(r#"{"type":"user"}"#), [] as [String; 0]);
        assert_eq!(step_line("not json"), [] as [String; 0]);
    }

    #[test]
    fn final_result_is_the_last_result_record() {
        let out = "{\"type\":\"result\",\"result\":\"first\"}\nnoise\n{\"type\":\"result\",\"result\":\"Verdict: approve\"}\n";
        assert_eq!(final_result(out), "Verdict: approve");
        assert_eq!(final_result(""), "");
    }

    #[test]
    fn a_model_codex_was_told_to_use_is_retried_not_taken_over() {
        let model = "ERROR: {\"code\":\"model_not_found\"}";
        let told = ["--model".to_owned(), "gpt-x".to_owned()];
        let back = |log: &str, extra: &[String], a| falls_back(log, "", extra, a);
        assert!(!back(model, &told, Allowance::Retried));
        assert!(!back(
            model,
            &["-m".to_owned(), "gpt-x".to_owned()],
            Allowance::Retried
        ));
        // Its own default model unserved: Claude takes over, as before.
        assert!(back(model, &[], Allowance::Retried));
        // Out of credits with a model given: Claude takes over.
        assert!(back(
            "You've hit your usage limit.",
            &told,
            Allowance::Retried
        ));
        assert!(!back("error: test failed", &told, Allowance::Retried));
    }

    #[test]
    fn roles_kitchn_does_not_retry_keep_their_take_over_and_a_retry_has_none() {
        let model = "ERROR: {\"code\":\"model_not_found\"}";
        let told = ["--model".to_owned(), "gpt-x".to_owned()];
        // An expediter or a commis told a model: Claude takes over, as before.
        assert!(falls_back(model, "", &told, Allowance::TakeOver));
        // The task's one retry: nothing runs after it, whatever failed.
        assert!(!falls_back(model, "", &[], Allowance::Spent));
        assert!(!falls_back("usage limit", "", &[], Allowance::Spent));
        let meta = |role: &str, extra: serde_json::Value| -> TaskMeta {
            let mut v = serde_json::json!({
                "id": "acme-i1", "role": role, "repo": "acme/shop", "root": "/r",
                "agent": "codex",
            });
            if let (Some(o), Some(e)) = (v.as_object_mut(), extra.as_object()) {
                o.extend(e.clone());
            }
            serde_json::from_value(v).unwrap_or_else(|e| unreachable!("{e}"))
        };
        let none = serde_json::json!({});
        assert_eq!(Allowance::of(None), Allowance::TakeOver);
        assert_eq!(
            Allowance::of(Some(&meta("expediter", none.clone()))),
            Allowance::TakeOver
        );
        assert_eq!(
            Allowance::of(Some(&meta("commis", none.clone()))),
            Allowance::TakeOver
        );
        assert_eq!(
            Allowance::of(Some(&meta("inspector", none))),
            Allowance::Retried
        );
        assert_eq!(
            Allowance::of(Some(&meta(
                "inspector",
                serde_json::json!({"retry_of": "acme-i1-inspect-1"})
            ))),
            Allowance::Spent
        );
    }

    #[test]
    fn a_limit_quoted_in_the_brief_is_not_codex_s_own() {
        let prompt = "Check the usage limit handling.";
        let log = format!("user\n{prompt}\nerror: tests failed\n");
        assert!(!falls_back(&log, prompt, &[], Allowance::TakeOver));
        assert!(falls_back(&log, "", &[], Allowance::TakeOver));
    }

    #[test]
    fn codex_unavailable_spots_limits_but_not_ordinary_failures() {
        assert!(codex_unavailable("Error: You've hit your usage limit."));
        assert!(codex_unavailable("HTTP 429 Too Many Requests"));
        assert!(!codex_unavailable("error: test failed in src/lib.rs"));
    }

    fn run_id(s: &str) -> RunId {
        s.parse().unwrap_or_else(|e| unreachable!("{e}"))
    }

    #[test]
    fn run_arguments_round_trip_in_order() {
        let mut run = Run {
            agent: Agent::Codex,
            id: None,
            worktree: "/w".into(),
            out: "/t/review.md".into(),
            prompt: "brief".into(),
            exit_file: "/t/exit.code".into(),
            bin: "/bin/codex".into(),
            label: "expedite #3".into(),
            subagent_cap: 3,
            budget: None,
            extra: vec!["--model".into(), "m".into()],
        };
        let tail = [
            "codex",
            "/w",
            "/t/review.md",
            "brief",
            "/t/exit.code",
            "/bin/codex",
            "expedite #3",
            "--model",
            "m",
        ];
        assert_eq!(run.to_args().get(3..), Some(&tail.map(str::to_owned)[..]));
        run.id = Some(run_id("acme-pr3-abc#9"));
        assert_eq!(
            run.to_args().get(..3).map(<[String]>::to_vec),
            Some(vec![
                "headless".into(),
                "--run".into(),
                "acme-pr3-abc#9".into()
            ]),
            "the run comes first"
        );
        assert_eq!(run.log(), PathBuf::from("/t/agent.log"));
    }

    #[test]
    fn claude_usage_is_the_last_results_reported_tokens_only() {
        let out = concat!(
            r#"{"type":"result","usage":{"input_tokens":1,"output_tokens":1}}"#,
            "\n",
            r#"{"type":"assistant"}"#,
            "\n",
            r#"{"type":"result","result":"Verdict: sound","usage":{"input_tokens":120,"cache_creation_input_tokens":30,"cache_read_input_tokens":4000,"output_tokens":55}}"#,
            "\n"
        );
        assert_eq!(
            claude_usage(out),
            Some(kitchn_core::Usage {
                input_tokens: 120,
                output_tokens: 55,
                cache_read_tokens: 4000,
                cache_write_tokens: 30,
            })
        );
        assert_eq!(claude_usage(""), None);
        assert_eq!(
            claude_usage(r#"{"type":"result","result":"x"}"#),
            None,
            "no usage reported: none, not zero"
        );
        assert_eq!(
            claude_usage(r#"{"type":"result","usage":{"output_tokens":5}}"#),
            None,
            "half a report is not filled in"
        );
    }

    #[test]
    fn claude_usage_counts_subagents_through_its_models() {
        // The live probe's result record (2.1.353, one subagent): `usage` is
        // the main agent's alone, `modelUsage` the run's.
        let out = concat!(
            r#"{"type":"result","result":"done","usage":{"input_tokens":4,"cache_creation_input_tokens":26063,"cache_read_input_tokens":49621,"output_tokens":168},"#,
            r#""modelUsage":{"claude-haiku-5-5":{"inputTokens":8,"outputTokens":311,"cacheReadInputTokens":76665,"cacheCreationInputTokens":56925,"costUSD":0.0099}}}"#,
            "\n"
        );
        assert_eq!(
            claude_usage(out),
            Some(kitchn_core::Usage {
                input_tokens: 8,
                output_tokens: 311,
                cache_read_tokens: 76665,
                cache_write_tokens: 56925,
            })
        );
        // Two models (a subagent on another one) add up.
        let two = r#"{"type":"result","modelUsage":{"a":{"inputTokens":1,"outputTokens":2},"b":{"inputTokens":3,"outputTokens":4,"cacheReadInputTokens":5}}}"#;
        assert_eq!(
            claude_usage(two),
            Some(kitchn_core::Usage {
                input_tokens: 4,
                output_tokens: 6,
                cache_read_tokens: 5,
                cache_write_tokens: 0,
            })
        );
        // A model half reported: the main agent's `usage` instead.
        let half = r#"{"type":"result","modelUsage":{"a":{"outputTokens":2}},"usage":{"input_tokens":7,"output_tokens":9}}"#;
        assert_eq!(claude_usage(half).map(|u| u.input_tokens), Some(7));
        assert_eq!(claude_usage(r#"{"type":"result","modelUsage":{}}"#), None);
    }

    #[test]
    fn a_runs_cap_and_budget_go_before_its_positional_arguments() {
        let run = Run {
            agent: Agent::Claude,
            id: None,
            worktree: "/w".into(),
            out: "/t/o.md".into(),
            prompt: "brief".into(),
            exit_file: "/t/exit.code".into(),
            bin: "claude".into(),
            label: "l".into(),
            subagent_cap: 2,
            budget: kitchn_core::UsdBudget::try_from("1.25".to_owned()).ok(),
            extra: Vec::new(),
        };
        assert_eq!(
            run.to_args().get(..6).map(<[String]>::to_vec),
            Some(
                [
                    "headless",
                    "--subagent-cap",
                    "2",
                    "--max-budget-usd",
                    "1.25",
                    "claude"
                ]
                .map(str::to_owned)
                .to_vec()
            )
        );
    }

    #[test]
    fn codex_usage_adds_its_turns_and_keeps_cached_input_apart() {
        let out = concat!(
            r#"{"type":"thread.started","thread_id":"t"}"#,
            "\n",
            r#"{"type":"turn.completed","usage":{"input_tokens":1000,"cached_input_tokens":400,"output_tokens":50}}"#,
            "\n",
            "not json\n",
            r#"{"type":"turn.completed","usage":{"input_tokens":200,"output_tokens":10}}"#,
            "\n"
        );
        assert_eq!(
            codex_usage(out),
            Some(kitchn_core::Usage {
                input_tokens: 800,
                output_tokens: 60,
                cache_read_tokens: 400,
                cache_write_tokens: 0,
            })
        );
        assert_eq!(codex_usage(""), None);
        assert_eq!(
            codex_usage(r#"{"type":"turn.failed","error":{"message":"usage limit"}}"#),
            None
        );
        assert_eq!(
            codex_usage(r#"{"type":"turn.completed","usage":{"input_tokens":5,"cached_input_tokens":9,"output_tokens":1}}"#)
                .map(|u| (u.input_tokens, u.cache_read_tokens)),
            Some((0, 5)),
            "a cache count past the input is held to it"
        );
    }

    #[test]
    fn codex_step_lines_are_commands_and_message_lines() {
        let cmd = r#"{"type":"item.completed","item":{"id":"1","type":"command_execution","command":"cargo test","status":"completed"}}"#;
        assert_eq!(codex_step_line(cmd), ["Bash cargo test"]);
        let msg = r#"{"type":"item.completed","item":{"id":"2","type":"agent_message","text":"\nVerdict: sound\nmore"}}"#;
        assert_eq!(codex_step_line(msg), ["Verdict: sound"]);
        let other = r#"{"type":"item.completed","item":{"id":"3","type":"file_change"}}"#;
        assert_eq!(codex_step_line(other), ["file change"]);
        assert_eq!(
            codex_step_line(r#"{"type":"turn.started"}"#),
            [] as [String; 0]
        );
        assert_eq!(codex_step_line("not json"), [] as [String; 0]);
    }

    /// A house with an inspection of `acme-i1` saved, its result written,
    /// and the headless run that wrote it.
    fn inspection(result: &str, agent: Agent) -> (tempfile::TempDir, kitchn_core::Home, Run) {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = kitchn_core::Home::new(tmp.path());
        let id =
            kitchn_core::TaskId::new("acme-i1-inspect-1").unwrap_or_else(|e| unreachable!("{e}"));
        let meta = kitchn_core::TaskMeta {
            id: id.clone(),
            role: kitchn_core::Role::Inspector,
            repo: "o/acme".into(),
            root: tmp.path().join("acme"),
            worktree: None,
            agent,
            window: None,
            block: None,
            issue: None,
            pr: None,
            branch: None,
            subject: kitchn_core::TaskId::new("acme-i1").ok(),
            created_at: None,
            released_at: None,
            done: None,
            extra: std::collections::BTreeMap::new(),
        };
        home.save(&meta).unwrap_or_else(|e| unreachable!("{e}"));
        let dir = home.task_dir(&id);
        let out = dir.join("inspection.md");
        fs::write(&out, result).unwrap_or_else(|e| unreachable!("{e}"));
        let run = Run {
            agent,
            id: Some(run_id("acme-i1-inspect-1#5")),
            worktree: tmp.path().into(),
            out,
            prompt: "brief".into(),
            exit_file: dir.join("exit.code"),
            bin: "claude".into(),
            label: "inspect".into(),
            subagent_cap: 3,
            budget: None,
            extra: vec!["--model".into(), "opus".into()],
        };
        (tmp, home, run)
    }

    #[test]
    fn an_inspections_end_carries_its_run_verdict_findings_and_usage() {
        let (_tmp, home, run) = inspection(
            "Subject: acme-i1\nVerdict: revise\nFindings:\n1. [high] a: b\n2. [low] c: d\n",
            Agent::Claude,
        );
        fs::write(
            run.jsonl(),
            r#"{"type":"result","usage":{"input_tokens":7,"output_tokens":3}}"#,
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        let end = ended(&run, &home, 0, (Agent::Claude, Some("opus".into())))
            .unwrap_or_else(|| unreachable!());
        assert_eq!(end.run, run_id("acme-i1-inspect-1#5"));
        assert_eq!(end.model.as_deref(), Some("opus"));
        assert_eq!(end.verdict, Some(kitchn_core::Verdict::Revise));
        assert_eq!(
            end.findings,
            Some(kitchn_core::Findings {
                high: 1,
                medium: 0,
                low: 1
            })
        );
        assert_eq!(end.usage.map(|u| u.output_tokens), Some(3));
    }

    #[test]
    fn codexs_end_carries_the_usage_it_reported() {
        let (_tmp, home, run) = inspection("Verdict: sound\n", Agent::Codex);
        fs::write(
            run.jsonl(),
            r#"{"type":"turn.completed","usage":{"input_tokens":70,"cached_input_tokens":20,"output_tokens":4}}"#,
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        let end = ended(&run, &home, 0, (Agent::Codex, Some("gpt-6-sol".into())))
            .unwrap_or_else(|| unreachable!());
        assert_eq!(
            end.usage
                .map(|u| (u.input_tokens, u.cache_read_tokens, u.output_tokens)),
            Some((50, 20, 4))
        );
    }

    #[test]
    fn a_fallback_takes_claudes_model_for_the_station() {
        let (_tmp, home, run) = inspection("Verdict: sound\n", Agent::Codex);
        assert_eq!(
            fallback_model(&home, &run).as_deref(),
            Some("opus"),
            "no settings: kitchn's default for an inspector on Claude"
        );
        let mut c = kitchn_core::Config::for_name("Dana");
        c.stations.inspector.agent = Some(Agent::Codex);
        c.stations.inspector.model = Some("nova-3".into());
        c.save(&home).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            fallback_model(&home, &run).as_deref(),
            Some("opus"),
            "Codex's model is not Claude's"
        );
        c.stations.inspector.agent = None;
        c.stations.inspector.model = Some("fable".into());
        c.save(&home).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(fallback_model(&home, &run).as_deref(), Some("fable"));
        let mut unknown = run;
        unknown.id = None;
        assert_eq!(
            fallback_model(&home, &unknown),
            None,
            "no run: no task to ask"
        );
    }

    #[test]
    fn a_brief_longer_than_any_argument_reaches_the_agent_whole() {
        let (tmp, _home, mut run) = inspection("", Agent::Claude);
        let bin = tmp.path().join("agent");
        crate::test_exe::write_file(
            &bin,
            "#!/bin/sh\ncat > \"$0.in\"\nprintf '%s\\n' \"$@\" > \"$0.args\"\n",
        );
        run.worktree = tmp.path().to_path_buf();
        run.prompt = "a line of the brief\n".repeat(100_000);
        for agent in [Agent::Claude, Agent::Codex] {
            let mut started = start(&run, agent, &bin.display().to_string(), &[])
                .unwrap_or_else(|e| unreachable!("{e:#}"));
            assert!(started.child.wait().is_ok_and(|s| s.success()));
            let got = |end: &str| {
                fs::read_to_string(tmp.path().join(format!("agent.{end}")))
                    .unwrap_or_else(|e| unreachable!("{e}"))
            };
            assert!(got("in") == run.prompt, "{agent}: the brief is not whole");
            assert!(!got("args").contains("of the brief"), "{agent}");
            assert_eq!(got("args").lines().any(|a| a == "-"), agent == Agent::Codex);
        }
    }

    #[test]
    fn a_failed_run_has_no_verdict_and_a_run_not_noted_has_no_end() {
        let (_tmp, home, mut run) = inspection("Verdict: sound\n", Agent::Claude);
        let failed = ended(&run, &home, 1, (Agent::Claude, None)).unwrap_or_else(|| unreachable!());
        assert_eq!(
            (failed.exit, failed.verdict, failed.findings),
            (1, None, None)
        );
        run.id = None;
        assert_eq!(ended(&run, &home, 0, (Agent::Claude, None)), None);
    }
}
