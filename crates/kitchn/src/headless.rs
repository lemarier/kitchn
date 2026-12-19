//! `kitchn headless`: runs one read-only, non-interactive worker (expediter,
//! commis, inspector) inside its Rex pane. It reports the worker's state to
//! Rex (OSC 7501), so the tab gets Rex's spinner, done marker and
//! notification like an agent's; the pane shows one line per step and the
//! result when done. The agent's raw output goes to `agent.log` next to the
//! exit file.

use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use kitchn_core::Agent;

/// What one headless run needs; the order of `kitchn headless`'s arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    /// Which agent.
    pub agent: Agent,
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
    /// Extra agent arguments, such as `--model x`.
    pub extra: Vec<String>,
}

impl Run {
    /// The arguments that start this run: `kitchn headless <these>`.
    #[must_use]
    pub fn to_args(&self) -> Vec<String> {
        let mut args = vec![
            "headless".to_owned(),
            self.agent.to_string(),
            self.worktree.display().to_string(),
            self.out.display().to_string(),
            self.prompt.clone(),
            self.exit_file.display().to_string(),
            self.bin.clone(),
            self.label.clone(),
        ];
        args.extend(self.extra.iter().cloned());
        args
    }

    fn log(&self) -> PathBuf {
        self.exit_file
            .parent()
            .map_or_else(|| PathBuf::from("agent.log"), |d| d.join("agent.log"))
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

/// The verdict word of a review or an inspection, from its `Verdict:` line.
#[must_use]
pub fn verdict_word(result: &str) -> Option<&'static str> {
    let line = result
        .lines()
        .find(|l| l.to_ascii_lowercase().contains("verdict"))?
        .to_ascii_lowercase();
    ["changes-requested", "approve", "blocked", "sound", "revise"]
        .into_iter()
        .find(|w| line.contains(w))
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
        .map(|items| {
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
        .unwrap_or_default()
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

/// Reports this pane's state to Rex. Each report replaces the last, so it
/// always carries the app and the message.
pub fn status(state: &str, msg: &str) {
    print!(
        "\x1b]7501;state={state}:id=kitchn:app=kitchn:msg={}\x1b\\",
        base64(msg.as_bytes())
    );
    let _ = std::io::stdout().flush();
}

/// A started agent: the process, and Claude's step lines as they come.
struct Started {
    child: Child,
    steps: Option<Receiver<String>>,
    jsonl: PathBuf,
}

fn start(run: &Run, agent: Agent, bin: &str, extra: &[String]) -> Result<Started> {
    let log_path = run.log();
    let log =
        File::create(&log_path).with_context(|| format!("creating {}", log_path.display()))?;
    let jsonl = PathBuf::from(format!("{}.jsonl", log_path.display()));
    match agent {
        Agent::Codex => {
            let child = Command::new(bin)
                .args(["exec", "-s", "read-only"])
                .args(extra)
                .arg("-C")
                .arg(&run.worktree)
                .arg("-o")
                .arg(&run.out)
                .arg(&run.prompt)
                .stdin(Stdio::null())
                .stdout(log.try_clone()?)
                .stderr(log)
                .spawn()
                .with_context(|| format!("starting {bin}"))?;
            Ok(Started {
                child,
                steps: None,
                jsonl,
            })
        }
        Agent::Claude => {
            let mut child = Command::new(bin)
                .args([
                    "-p",
                    "--permission-mode",
                    "plan",
                    "--output-format",
                    "stream-json",
                    "--verbose",
                ])
                .args(extra)
                .arg(&run.prompt)
                .current_dir(&run.worktree)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(log)
                .spawn()
                .with_context(|| format!("starting {bin}"))?;
            let stdout = child.stdout.take().context("no output from the agent")?;
            let (tx, rx) = mpsc::channel();
            let raw_path = jsonl.clone();
            let steps_path = log_path.clone();
            std::thread::spawn(move || {
                let mut raw = File::create(&raw_path).ok();
                let mut steps = OpenOptions::new().append(true).open(&steps_path).ok();
                // `claude -p` draws no status line: its rate limits come in the stream.
                let home = kitchn_core::Home::from_env().ok();
                for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                    if let Some(f) = raw.as_mut() {
                        let _ = writeln!(f, "{line}");
                    }
                    if let Some(home) = &home {
                        crate::usage::note_claude_stream(home, &line);
                    }
                    for step in step_line(&line) {
                        if let Some(f) = steps.as_mut() {
                            let _ = writeln!(f, "{step}");
                        }
                        if tx.send(step).is_err() {
                            return;
                        }
                    }
                }
            });
            Ok(Started {
                child,
                steps: Some(rx),
                jsonl,
            })
        }
    }
}

fn last_line(path: &Path) -> String {
    fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .unwrap_or_default()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn columns() -> usize {
    crossterm::terminal::size().map_or(100, |(c, _)| usize::from(c))
}

/// Waits for the agent, showing each step and a spinner line. Returns its exit code.
fn watch(run: &Run, started: &mut Started, began: Instant) -> Result<i32> {
    const SPIN: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
    let cols = columns();
    let mut tick = 0usize;
    let mut last_step = String::new();
    loop {
        if let Some(rx) = &started.steps {
            while let Ok(step) = rx.try_recv() {
                let shown: String = step.chars().take(cols.saturating_sub(3)).collect();
                print!("\r\x1b[K\x1b[2m· \x1b[0m{shown}\n");
                last_step = step;
            }
        } else {
            last_step = last_line(&run.log());
        }
        if let Some(code) = started.child.try_wait()? {
            if let Some(rx) = &started.steps {
                // The reader thread may still hold the last steps.
                std::thread::sleep(Duration::from_millis(100));
                while let Ok(step) = rx.try_recv() {
                    print!("\r\x1b[K\x1b[2m· \x1b[0m{step}\n");
                }
            }
            return Ok(code.code().unwrap_or(1));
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

/// Runs the agent to the end; returns its exit code and the agent that ran.
fn run_agent(run: &Run, began: Instant) -> Result<(i32, Agent)> {
    let mut started = start(run, run.agent, &run.bin, &run.extra)?;
    let mut code = watch(run, &mut started, began)?;
    let mut agent = run.agent;
    if agent == Agent::Codex
        && code != 0
        && codex_unavailable(&fs::read_to_string(run.log()).unwrap_or_default())
        && let Ok(claude) = crate::launch::agent_bin(Agent::Claude)
    {
        print!(
            "\r\x1b[K\x1b[33mCodex cannot run this (out of credits, rate limited or model unavailable); running it with Claude instead.\x1b[0m\n\n"
        );
        if let Some(dir) = run.exit_file.parent() {
            fs::write(dir.join("agent.used"), "claude\n").context("writing agent.used")?;
        }
        agent = Agent::Claude;
        status("working", &format!("{} → claude: working", run.label));
        started = start(run, agent, &claude, &[])?;
        code = watch(run, &mut started, began)?;
    }
    if agent == Agent::Claude {
        let result = final_result(&fs::read_to_string(&started.jsonl).unwrap_or_default());
        fs::write(&run.out, result).with_context(|| format!("writing {}", run.out.display()))?;
    }
    Ok((code, agent))
}

/// `kitchn headless`.
///
/// # Errors
/// When the agent cannot start or its files cannot be written.
pub fn main(run: &Run) -> Result<()> {
    status("working", &format!("{}: working", run.label));
    println!(
        "\x1b[1m{}\x1b[0m  {}\n\x1b[2mraw output: {}\x1b[0m\n",
        run.label,
        run.agent,
        run.log().display()
    );
    let began = Instant::now();
    let (code, _) = match run_agent(run, began) {
        Ok(done) => done,
        Err(e) => {
            let _ = fs::write(&run.exit_file, "1\n");
            status("error", &format!("{}: failed to start", run.label));
            return Err(e);
        }
    };
    fs::write(&run.exit_file, format!("{code}\n")).context("writing the exit code")?;
    print!("\r\x1b[K");
    let result = fs::read_to_string(&run.out).unwrap_or_default();
    let t = began.elapsed().as_secs();
    if code == 0 && !result.trim().is_empty() {
        let word = verdict_word(&result).unwrap_or("finished");
        status("done", &format!("{}: {word}", run.label));
        println!(
            "\x1b[32m✓ done\x1b[0m in {}m{:02}s  \x1b[2m{}\x1b[0m\n\n{result}",
            t / 60,
            t % 60,
            run.out.display()
        );
        Ok(())
    } else {
        status("error", &format!("{}: failed (exit {code})", run.label));
        println!(
            "\x1b[31m✗ failed\x1b[0m (exit {code}) after {}m{:02}s. Last output:\n",
            t / 60,
            t % 60
        );
        let log = fs::read_to_string(run.log()).unwrap_or_default();
        let lines: Vec<&str> = log.lines().collect();
        for l in lines.iter().skip(lines.len().saturating_sub(30)) {
            println!("{l}");
        }
        Err(crate::util::Exit(u8::try_from(code.clamp(1, 255)).unwrap_or(1)).into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    }

    #[test]
    fn step_lines_come_from_tool_calls_and_text() {
        let tool = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Read","input":{"file_path":"src/main.rs"}},{"type":"text","text":"Looking at main\nmore"}]}}"#;
        assert_eq!(step_line(tool), ["Read src/main.rs", "Looking at main"]);
        assert!(step_line(r#"{"type":"user"}"#).is_empty());
        assert!(step_line("not json").is_empty());
    }

    #[test]
    fn final_result_is_the_last_result_record() {
        let out = "{\"type\":\"result\",\"result\":\"first\"}\nnoise\n{\"type\":\"result\",\"result\":\"Verdict: approve\"}\n";
        assert_eq!(final_result(out), "Verdict: approve");
        assert_eq!(final_result(""), "");
    }

    #[test]
    fn codex_unavailable_spots_limits_but_not_ordinary_failures() {
        assert!(codex_unavailable("Error: You've hit your usage limit."));
        assert!(codex_unavailable("HTTP 429 Too Many Requests"));
        assert!(!codex_unavailable("error: test failed in src/lib.rs"));
    }

    #[test]
    fn run_arguments_round_trip_in_order() {
        let run = Run {
            agent: Agent::Codex,
            worktree: "/w".into(),
            out: "/t/review.md".into(),
            prompt: "brief".into(),
            exit_file: "/t/exit.code".into(),
            bin: "/bin/codex".into(),
            label: "expedite #3".into(),
            extra: vec!["--model".into(), "m".into()],
        };
        assert_eq!(
            run.to_args(),
            [
                "headless",
                "codex",
                "/w",
                "/t/review.md",
                "brief",
                "/t/exit.code",
                "/bin/codex",
                "expedite #3",
                "--model",
                "m"
            ]
        );
        assert_eq!(run.log(), PathBuf::from("/t/agent.log"));
    }
}
