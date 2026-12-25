//! kitchn's notifications to the owner. They go through Rex: an OSC 777
//! notification written to a pane's terminal, which the Rex app shows as a
//! notification of its own, with Rex's icon, and clicking it opens that pane.
//! Only without a pane to write to does kitchn fall back to `osascript`,
//! which shows Script Editor's icon and opens nothing.

use std::io::Write;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use kitchn_core::{BlockId, Home, RexCli, Role, TaskId, TaskMeta};

use crate::human::TITLE_CHARS;

/// The longest body kept, in characters.
const BODY_CHARS: usize = 200;

/// One notification: a title and a line under it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    title: String,
    body: String,
}

impl Notice {
    /// A notice of `title` and `body`, each made one line of printable
    /// text and cut to length. A title has no `;`, which OSC 777 uses
    /// between its fields.
    #[must_use]
    pub fn new(title: &str, body: &str) -> Self {
        Self {
            title: clean(&title.replace(';', ","), TITLE_CHARS),
            body: clean(body, BODY_CHARS),
        }
    }

    /// The title.
    #[must_use]
    pub fn title(&self) -> &str {
        &self.title
    }

    /// The body.
    #[must_use]
    pub fn body(&self) -> &str {
        &self.body
    }

    /// The OSC 777 sequence a terminal shows this notice from.
    #[must_use]
    pub fn sequence(&self) -> String {
        format!("\x1b]777;notify;{};{}\x1b\\", self.title, self.body)
    }
}

/// `text` on one line, without control characters, at most `max` characters
/// (an ellipsis ends a cut).
fn clean(text: &str, max: usize) -> String {
    let one: String = text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .filter(|c| !c.is_control())
        .collect();
    if one.chars().count() <= max {
        return one;
    }
    let mut cut: String = one.chars().take(max.saturating_sub(1)).collect();
    cut.push('…');
    cut
}

/// What a task is called, in the words its brief gives it: the issue's
/// title, or the first line of a task written as text. A task whose brief
/// has neither is named as the board names it.
#[must_use]
pub fn task_title(home: &Home, meta: &TaskMeta) -> String {
    let brief = std::fs::read_to_string(home.task_dir(&meta.id).join("brief.md"));
    brief
        .ok()
        .and_then(|b| title_in_brief(&b))
        .unwrap_or_else(|| crate::human::named(meta))
}

/// The first line under a brief's `## Issue` or `## Task` heading.
fn title_in_brief(brief: &str) -> Option<String> {
    let mut lines = brief.lines();
    lines.find(|l| l.starts_with("## Issue") || l.starts_with("## Task"))?;
    lines
        .map(str::trim)
        .find(|l| !l.is_empty())
        .filter(|l| !l.starts_with('#'))
        .and_then(crate::human::short_title)
}

/// What happened, as the owner reads it, for a task that reached `state`
/// (as `kitchn status` says it: `done`, `failed`, `blocked:…`), with its
/// open question when it asks one.
fn what_happened(role: Role, state: &str, question: Option<&str>) -> String {
    if let Some(q) = question.filter(|_| state.starts_with("blocked")) {
        return format!("asks: {q}");
    }
    match (state, role) {
        ("done", Role::Cook) => "done · ready for inspection".into(),
        ("done", Role::Inspector) => "inspection done".into(),
        ("done", Role::Expediter) => "review done".into(),
        ("done", Role::Gardener | Role::Commis | Role::Drafter) => "done".into(),
        ("failed", _) => "failed".into(),
        (s, _) => match s.strip_prefix("blocked:") {
            Some(why) => format!("blocked: {}", why.replace(['_', '-'], " ")),
            None => s.to_owned(),
        },
    }
}

/// The notice for task `id` reaching `state`: its title, then what
/// happened and its project (as the board names it, not its repository).
///
/// # Errors
/// When the task cannot be read.
pub fn of_task(home: &Home, id: &TaskId, state: &str) -> Result<(Notice, TaskMeta)> {
    let meta = home.load(id)?;
    let question = kitchn_core::questions(home, id)
        .into_iter()
        .rev()
        .find(kitchn_core::Question::is_open)
        .map(|q| q.text);
    let what = what_happened(meta.role, state, question.as_deref());
    let project = crate::workspace::project_of(home, &meta.root);
    let notice = Notice::new(&task_title(home, &meta), &format!("{what} · {project}"));
    Ok((notice, meta))
}

/// How a notice reached the owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Posted {
    /// Through Rex, from a pane.
    Rex,
    /// Through `osascript`, because no pane could take it: why the last
    /// one could not, when one was tried.
    Osascript(Option<String>),
    /// Nowhere: no pane took it and `osascript` failed too, as said.
    Nowhere(String),
}

/// Posts `notice` from pane `block`, else from the pane this runs in
/// (`REX_BLOCK`), else with `osascript`.
#[must_use]
pub fn post(rex: &RexCli, block: Option<&BlockId>, notice: &Notice) -> Posted {
    let here = std::env::var("REX_BLOCK")
        .ok()
        .and_then(|b| BlockId::new(&b).ok());
    let mut why = None;
    for b in block.into_iter().chain(here.as_ref()) {
        match through_rex(rex, b, notice) {
            Ok(()) => return Posted::Rex,
            Err(e) => why = Some(format!("{b}: {e:#}")),
        }
    }
    match osascript("osascript", notice) {
        Ok(()) => Posted::Osascript(why),
        Err(e) => Posted::Nowhere(format!(
            "{}osascript: {e:#}",
            why.map(|w| format!("{w}; ")).unwrap_or_default()
        )),
    }
}

/// Writes `notice` to the terminal of pane `block`, where Rex reads it.
fn through_rex(rex: &RexCli, block: &BlockId, notice: &Notice) -> Result<()> {
    let process = rex.pane_process(block)?.context("the pane is gone")?;
    let pid = process
        .foreground
        .or(process.child)
        .context("the pane runs nothing")?
        .pid;
    let tty = terminal_of(pid)?;
    write_terminal(&tty, &notice.sequence())
}

/// The terminal device of process `pid`, as `/dev/ttysN`.
fn terminal_of(pid: u32) -> Result<String> {
    let out = Command::new("/bin/ps")
        .args(["-o", "tty=", "-p", &pid.to_string()])
        .stderr(Stdio::null())
        .output()
        .context("running ps")?;
    terminal_path(&String::from_utf8_lossy(&out.stdout))
}

/// `/dev/<name>` for a terminal name `ps` printed, refusing anything but a
/// pseudo-terminal's (`ttys` and digits).
fn terminal_path(name: &str) -> Result<String> {
    let name = name.trim();
    let digits = name.strip_prefix("ttys").unwrap_or_default();
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        bail!("not a pseudo-terminal: {name:?}");
    }
    Ok(format!("/dev/{name}"))
}

/// Writes `text` to terminal `tty` in one write. A child process opens it,
/// so kitchn never takes the terminal as its own controlling terminal.
fn write_terminal(tty: &str, text: &str) -> Result<()> {
    let mut child = Command::new("/bin/dd")
        .arg(format!("of={tty}"))
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("running dd")?;
    if let Some(mut input) = child.stdin.take() {
        input.write_all(text.as_bytes())?;
    }
    let status = child.wait()?;
    if !status.success() {
        bail!("could not write to {tty}");
    }
    Ok(())
}

/// The last resort: a macOS notification from Script Editor, through
/// `program` (`osascript`). An error when it cannot run or fails.
fn osascript(program: &str, notice: &Notice) -> Result<()> {
    let status = Command::new(program)
        .args([
            "-e",
            "on run argv",
            "-e",
            "display notification (item 2 of argv) with title (item 1 of argv)",
            "-e",
            "end run",
            notice.title(),
            notice.body(),
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .with_context(|| format!("running {program}"))?;
    if !status.success() {
        bail!("{program} failed ({status})");
    }
    Ok(())
}

/// `kitchn notify`: a notice for task `task` reaching `state`, or of
/// `title` and `body`, from pane `block` (by default the task's).
///
/// # Errors
/// When the task cannot be read, or neither a task nor a title is given.
pub fn run_notify(
    task: Option<&str>,
    state: Option<&str>,
    text: Option<(&str, &str)>,
    block: Option<&str>,
) -> Result<()> {
    let block = block.map(BlockId::new).transpose()?;
    let (notice, block) = match (task, text) {
        (Some(id), _) => {
            let home = Home::from_env()?;
            let (notice, meta) = of_task(&home, &TaskId::new(id)?, state.unwrap_or("done"))?;
            (notice, block.or(meta.block))
        }
        (None, Some((title, body))) => (Notice::new(title, body), block),
        (None, None) => bail!("give --task, or --title and --body"),
    };
    match post(&RexCli::from_env(), block.as_ref(), &notice) {
        Posted::Rex | Posted::Osascript(None) => Ok(()),
        Posted::Osascript(Some(why)) => {
            crate::human::warn(&format!(
                "notified with osascript; Rex could not take it ({why})"
            ));
            Ok(())
        }
        Posted::Nowhere(why) => bail!("could not notify: {why}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_notice_is_one_clean_line_and_its_sequence_is_osc_777() {
        let n = Notice::new("Fix the\tlogin; page", "done\n· shop\x07");
        assert_eq!(n.title(), "Fix the login, page");
        assert_eq!(n.body(), "done · shop");
        assert_eq!(
            n.sequence(),
            "\x1b]777;notify;Fix the login, page;done · shop\x1b\\"
        );
    }

    #[test]
    fn a_long_title_is_cut_on_a_character_with_an_ellipsis() {
        let n = Notice::new(&"é".repeat(100), "");
        assert_eq!(n.title().chars().count(), TITLE_CHARS);
        assert!(n.title().ends_with('…'));
        assert_eq!(Notice::new("", "").sequence(), "\x1b]777;notify;;\x1b\\");
    }

    #[test]
    fn a_brief_gives_its_issue_title_or_its_first_task_line() {
        let issue = "# Cook brief: shop-i4 #4\n\n## Issue\n\nAdd a price label\nhttps://x/4\n";
        assert_eq!(title_in_brief(issue).as_deref(), Some("Add a price label"));
        let text = "# Cook brief: s\n## Task (written by Dana; no issue)\n\n  Drop the header on phones\n\nmore\n";
        assert_eq!(
            title_in_brief(text).as_deref(),
            Some("Drop the header on phones")
        );
        assert_eq!(title_in_brief("# Cook brief: s\n\nno heading\n"), None);
        assert_eq!(title_in_brief("## Task\n\n## Next\n"), None);
        let token = crate::util::fake_github_token();
        let leak = title_in_brief(&format!("## Task\n\nuse {token} here\n")).unwrap_or_default();
        assert!(leak.starts_with("use ") && !leak.contains(&token), "{leak}");
    }

    #[test]
    fn what_happened_reads_as_words_and_a_question_is_quoted() {
        assert_eq!(
            what_happened(Role::Cook, "done", None),
            "done · ready for inspection"
        );
        assert_eq!(
            what_happened(Role::Inspector, "done", None),
            "inspection done"
        );
        assert_eq!(
            what_happened(Role::Cook, "blocked:question", Some("Which port?")),
            "asks: Which port?"
        );
        assert_eq!(
            what_happened(Role::Cook, "blocked:needs_approval", None),
            "blocked: needs approval"
        );
        // A question left open does not turn a finished task into one asking.
        assert_eq!(what_happened(Role::Cook, "failed", Some("Q")), "failed");
    }

    #[test]
    fn a_task_reads_its_title_question_and_project() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("kr"));
        let id = TaskId::new("shop-i4").unwrap_or_else(|e| unreachable!("{e}"));
        let meta: TaskMeta = serde_json::from_value(serde_json::json!({
            "id": "shop-i4", "role": "cook", "repo": "dana/shop-web", "root": "/r/shop",
            "agent": "claude", "issue": 4, "branch": "dana/price-label"
        }))
        .unwrap_or_else(|e| unreachable!("{e}"));
        home.save(&meta).unwrap_or_else(|e| unreachable!("{e}"));
        let (n, _) = of_task(&home, &id, "done").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(n.title(), "#4 price label", "no brief: the board's name");
        assert_eq!(n.body(), "done · ready for inspection · shop");
        std::fs::write(
            home.task_dir(&id).join("brief.md"),
            "# Cook brief: shop-i4 #4\n\n## Issue\n\nAdd a price label to the shop page\n",
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        let mut m = meta;
        let asking = kitchn_core::Asking::text("Euros or dollars?");
        kitchn_core::ask(&home, &mut m, asking, "2026-12-21T00:00:00Z")
            .unwrap_or_else(|e| unreachable!("{e}"));
        let (n, _) =
            of_task(&home, &id, "blocked:question").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(n.title(), "Add a price label to the shop page");
        assert_eq!(n.body(), "asks: Euros or dollars? · shop");
        assert!(
            of_task(
                &home,
                &TaskId::new("gone").unwrap_or_else(|e| unreachable!("{e}")),
                "done"
            )
            .is_err()
        );
    }

    #[test]
    fn a_plan_is_notified_by_its_goals_first_line() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("kr"));
        let title = |id: &str, goal: &str| {
            let meta: TaskMeta = serde_json::from_value(serde_json::json!({
                "id": id, "role": "gardener", "repo": "acme/shop", "root": "/r/shop",
                "agent": "claude", "goal": goal
            }))
            .unwrap_or_else(|e| unreachable!("{e}"));
            home.save(&meta).unwrap_or_else(|e| unreachable!("{e}"));
            let (n, _) = of_task(&home, &meta.id, "done").unwrap_or_else(|e| unreachable!("{e}"));
            n.title().to_owned()
        };
        assert_eq!(
            title("shop-plan-a", "Export orders\n\nAs CSV, with a header row"),
            "Export orders…"
        );
        assert_eq!(title("shop-plan-b", ""), "shop-plan-b");
    }

    #[test]
    fn an_osascript_that_fails_or_is_missing_is_an_error() {
        let n = Notice::new("t", "b");
        let failed = osascript("/usr/bin/false", &n).map_err(|e| format!("{e:#}"));
        assert_eq!(
            failed,
            Err("/usr/bin/false failed (exit status: 1)".to_owned())
        );
        assert!(osascript("/nonexistent/osascript", &n).is_err());
        assert!(osascript("/usr/bin/true", &n).is_ok());
    }

    #[test]
    fn only_a_pseudo_terminal_is_written_to() {
        assert_eq!(
            terminal_path("ttys011\n").ok().as_deref(),
            Some("/dev/ttys011")
        );
        for bad in ["", "??", "ttys", "console", "ttys1/../../etc", "tty0"] {
            assert!(terminal_path(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_pane_rex_cannot_find_falls_back_to_osascript_and_says_why() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let rex = crate::test_rex::script(tmp.path(), "  *) exit 1 ;;");
        let b = BlockId::new("block:1").unwrap_or_else(|e| unreachable!("{e}"));
        let Err(e) = through_rex(&rex, &b, &Notice::new("t", "b")) else {
            unreachable!("a refused pane took the notice");
        };
        assert!(!format!("{e:#}").is_empty());
    }
}
