//! A settled review as a draft the owner can post: its event, its summary,
//! its inline comments and, for a second read, the earlier points, read
//! from the expediter's output (or the owner's edit of it).

use std::fmt;
use std::str::FromStr;

use anyhow::{Result, bail};
use serde_json::{Value, json};

/// What a posted review says about the pull request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// Approve it.
    Approve,
    /// Comment only.
    Comment,
    /// Request changes.
    RequestChanges,
}

impl Event {
    /// The event as GitHub's review API names it.
    #[must_use]
    pub const fn github(self) -> &'static str {
        match self {
            Self::Approve => "APPROVE",
            Self::Comment => "COMMENT",
            Self::RequestChanges => "REQUEST_CHANGES",
        }
    }

    /// The event a review's verdict asks for: a blocked review only
    /// comments.
    fn of_verdict(verdict: &str) -> Option<Self> {
        match verdict.trim().to_lowercase().as_str() {
            "approve" => Some(Self::Approve),
            "changes-requested" | "changes requested" => Some(Self::RequestChanges),
            "blocked" => Some(Self::Comment),
            _ => None,
        }
    }
}

impl fmt::Display for Event {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(match self {
            Self::Approve => "approve",
            Self::Comment => "comment",
            Self::RequestChanges => "request changes",
        })
    }
}

impl FromStr for Event {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        match s.trim().to_lowercase().replace('-', " ").as_str() {
            "approve" => Ok(Self::Approve),
            "comment" => Ok(Self::Comment),
            "request changes" | "changes requested" => Ok(Self::RequestChanges),
            other => bail!("unknown event {other:?}: use approve, comment or request changes"),
        }
    }
}

/// An inline comment at a line of the head's version of a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Comment {
    /// The file, from the repository's root.
    pub path: String,
    /// The line, from 1.
    pub line: u32,
    /// What it says.
    pub body: String,
}

/// What a second read found of an earlier point.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointStatus {
    /// The author fixed it.
    Fixed,
    /// It still stands.
    StillOpen,
    /// The author replied and disagrees.
    Disputed,
}

impl fmt::Display for PointStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(match self {
            Self::Fixed => "fixed",
            Self::StillOpen => "still open",
            Self::Disputed => "disputed",
        })
    }
}

impl FromStr for PointStatus {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        match s.trim().to_lowercase().replace('-', " ").as_str() {
            "fixed" => Ok(Self::Fixed),
            "still open" | "open" => Ok(Self::StillOpen),
            "disputed" => Ok(Self::Disputed),
            other => bail!("unknown status {other:?}: use fixed, still open or disputed"),
        }
    }
}

/// An earlier point and what became of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Point {
    /// Fixed, still open or disputed.
    pub status: PointStatus,
    /// The point, in a few words.
    pub text: String,
}

/// A review as it would be posted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Draft {
    /// Approve, comment or request changes.
    pub event: Event,
    /// The review's body.
    pub summary: String,
    /// Findings with no file and line: posted in the body.
    pub general: Vec<String>,
    /// Findings at a file and line: posted inline.
    pub comments: Vec<Comment>,
    /// A second read's verdict on each earlier point.
    pub points: Vec<Point>,
}

/// The part of a review a line belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Part {
    Preamble,
    Summary,
    Findings,
    Points,
    Gaps,
}

/// `line` as `<n>. <rest>`: the rest of a numbered item.
fn numbered(line: &str) -> Option<&str> {
    let (n, rest) = line.split_once(". ")?;
    (!n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())).then_some(rest)
}

/// `[high] ` and the like at the start of a finding, dropped: the owner
/// posts the finding in their own voice.
fn without_severity(text: &str) -> &str {
    match text.strip_prefix('[').and_then(|t| t.split_once("] ")) {
        Some((sev, rest)) if !sev.contains(' ') => rest,
        Some(_) | None => text,
    }
}

/// A finding at `path:line:` (or `path:line-end:`), as an inline comment.
fn located(text: &str) -> Option<Comment> {
    let (at, body) = text.split_once(": ")?;
    let (path, lines) = at.rsplit_once(':')?;
    let first = lines.split('-').next()?;
    let line: u32 = first.parse().ok().filter(|l| *l > 0)?;
    if path.is_empty() || path.contains(char::is_whitespace) {
        return None;
    }
    Some(Comment {
        path: path.to_owned(),
        line,
        body: body.trim().to_owned(),
    })
}

fn point(text: &str) -> Option<Point> {
    let (status, rest) = text.split_once(':')?;
    Some(Point {
        status: status.parse().ok()?,
        text: rest.trim().to_owned(),
    })
}

/// Whether a findings line says there are none.
fn says_none(line: &str) -> bool {
    matches!(
        line.trim().trim_end_matches('.').to_lowercase().as_str(),
        "none" | "no findings" | "-"
    )
}

/// Reads a review: `Verdict:` (or the owner's `Event:`), `Summary:`,
/// `Earlier points:`, `Findings:` and `Gaps:`. Each numbered finding with a
/// `path:line:` becomes an inline comment, any other stays in the body;
/// lines that follow an item, until the next one, continue it.
///
/// # Errors
/// When it names no verdict or event, or one kitchn does not know.
pub fn parse(text: &str) -> Result<Draft> {
    let mut event = None;
    let mut part = Part::Preamble;
    let mut summary: Vec<String> = Vec::new();
    let mut findings: Vec<String> = Vec::new();
    let mut points: Vec<String> = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        let field = |key: &str| {
            line.get(..key.len())
                .filter(|h| h.eq_ignore_ascii_case(key))
                .map(|_| line.get(key.len()..).unwrap_or_default().trim())
        };
        if let Some(v) = field("Verdict:") {
            if event.is_none() {
                event = Some(Event::of_verdict(v).ok_or_else(|| {
                    anyhow::anyhow!("unknown verdict {v:?}: approve, changes-requested or blocked")
                })?);
            }
            continue;
        }
        if let Some(v) = field("Event:") {
            event = Some(v.parse()?);
            continue;
        }
        if field("Head:").is_some() {
            continue;
        }
        let (next, rest) = if let Some(v) = field("Summary:") {
            (Part::Summary, v)
        } else if let Some(v) = field("Earlier points:") {
            (Part::Points, v)
        } else if let Some(v) = field("Findings:") {
            (Part::Findings, v)
        } else if let Some(v) = field("Gaps:") {
            (Part::Gaps, v)
        } else {
            (part, line)
        };
        part = next;
        if rest.is_empty() {
            continue;
        }
        let items = match part {
            Part::Preamble | Part::Summary => {
                summary.push(rest.to_owned());
                continue;
            }
            Part::Gaps => continue,
            Part::Findings if says_none(rest) => continue,
            Part::Findings => &mut findings,
            Part::Points => &mut points,
        };
        match (numbered(rest), items.last_mut()) {
            (Some(item), _) => items.push(item.to_owned()),
            (None, Some(last)) => {
                last.push('\n');
                last.push_str(rest);
            }
            (None, None) => items.push(rest.to_owned()),
        }
    }
    let Some(event) = event else {
        bail!("the review names no verdict: nothing to post");
    };
    let (mut comments, mut general) = (Vec::new(), Vec::new());
    for f in &findings {
        let f = without_severity(f);
        match located(f) {
            Some(c) => comments.push(c),
            None => general.push(f.to_owned()),
        }
    }
    let points = points.iter().filter_map(|p| point(p)).collect();
    Ok(Draft {
        event,
        summary: summary.join("\n"),
        general,
        comments,
        points,
    })
}

impl Draft {
    /// The review's body: the summary, then the findings with no line.
    #[must_use]
    pub fn body(&self) -> String {
        let mut parts = Vec::new();
        if !self.summary.trim().is_empty() {
            parts.push(self.summary.trim().to_owned());
        }
        if !self.general.is_empty() {
            parts.push(
                self.general
                    .iter()
                    .map(|g| format!("- {}", g.replace('\n', "\n  ")))
                    .collect::<Vec<_>>()
                    .join("\n"),
            );
        }
        parts.join("\n\n")
    }

    /// The draft in the shape [`parse`] reads, for the owner to edit.
    #[must_use]
    pub fn render(&self) -> String {
        let mut lines = vec![
            format!("Event: {}", self.event),
            format!("Summary: {}", self.summary),
        ];
        if !self.points.is_empty() {
            lines.push("Earlier points:".to_owned());
            lines.extend(
                self.points
                    .iter()
                    .zip(1..)
                    .map(|(p, n)| format!("{n}. {}: {}", p.status, p.text)),
            );
        }
        lines.push("Findings:".to_owned());
        let located = self
            .comments
            .iter()
            .map(|c| format!("{}:{}: {}", c.path, c.line, c.body));
        lines.extend(
            located
                .chain(self.general.iter().cloned())
                .zip(1..)
                .map(|(f, n)| format!("{n}. {f}")),
        );
        lines.push(String::new());
        lines.join("\n")
    }

    /// The review as GitHub's `POST /pulls/{n}/reviews` takes it, pinned to
    /// `head`: comments on the head's side of the diff. Its body ends with
    /// `marker`, an HTML comment GitHub does not show, by which kitchn finds
    /// the review again when a post's outcome is unknown.
    #[must_use]
    pub fn github_payload(&self, head: &str, marker: &str) -> Value {
        let comments: Vec<Value> = self
            .comments
            .iter()
            .map(|c| json!({"path": c.path, "line": c.line, "side": "RIGHT", "body": c.body}))
            .collect();
        let mut body = self.body();
        if body.is_empty() && self.event != Event::Approve && comments.is_empty() {
            // GitHub refuses a comment or a request for changes with nothing in it.
            body = format!("{}.", self.event);
        }
        let body = if body.is_empty() {
            marker.to_owned()
        } else {
            format!("{body}\n\n{marker}")
        };
        json!({
            "commit_id": head,
            "event": self.event.github(),
            "body": body,
            "comments": comments,
        })
    }

    /// The draft as the owner's question shows it: event, body, inline
    /// comments with their file and line, and the earlier points.
    #[must_use]
    pub fn shown(&self) -> String {
        let mut lines = vec![format!("Event: {}", self.event)];
        let body = self.body();
        if !body.is_empty() {
            lines.push(String::new());
            lines.push(body);
        }
        if !self.points.is_empty() {
            lines.push(String::new());
            lines.push("Earlier points:".to_owned());
            lines.extend(
                self.points
                    .iter()
                    .map(|p| format!("- {}: {}", p.status, p.text)),
            );
        }
        lines.push(String::new());
        if self.comments.is_empty() {
            lines.push("No inline comments.".to_owned());
        } else {
            lines.push(format!("Inline comments ({}):", self.comments.len()));
            lines.extend(
                self.comments
                    .iter()
                    .map(|c| format!("- {}:{}: {}", c.path, c.line, c.body)),
            );
        }
        lines.push(String::new());
        lines.join("\n")
    }
}

/// How to write code that holds a backtick so GitHub shows it whole.
pub const BACKTICK_FIX: &str = "code that holds a backtick goes in a double-backtick span with a space inside each end (`` html`<p>${s}</p>` ``), a longer run when it holds a double backtick, or a fenced block";

/// The length of the run of backticks at `at` in `b`.
fn run(b: &[u8], at: usize) -> usize {
    b.get(at..)
        .map_or(0, |r| r.iter().take_while(|&&c| c == b'`').count())
}

/// Whether `line` has a code span that ends in a backslash, with a backtick
/// after it on the line: a backslash meant to escape a backtick inside the
/// span, which Markdown does not do (the span ends there).
fn span_ends_in_backslash(line: &str) -> bool {
    let bytes = line.as_bytes();
    let mut at = 0;
    while let Some(&byte) = bytes.get(at) {
        if byte == b'\\' {
            // An escaped character outside a span: `\`` is a literal backtick.
            at = at.saturating_add(2);
            continue;
        }
        if byte != b'`' {
            at = at.saturating_add(1);
            continue;
        }
        let width = run(bytes, at);
        let start = at.saturating_add(width);
        let mut scan = start;
        let mut close = None;
        while let Some(&next) = bytes.get(scan) {
            if next == b'`' {
                let other = run(bytes, scan);
                if other == width {
                    close = Some(scan);
                    break;
                }
                scan = scan.saturating_add(other);
            } else {
                scan = scan.saturating_add(1);
            }
        }
        match close {
            Some(end) => {
                let escaped = end > start && bytes.get(end.saturating_sub(1)) == Some(&b'\\');
                let more = bytes
                    .get(end.saturating_add(width)..)
                    .is_some_and(|rest| rest.contains(&b'`'));
                if escaped && more {
                    return true;
                }
                at = end.saturating_add(width);
            }
            // An unmatched run is literal backticks.
            None => at = start,
        }
    }
    false
}

/// The first line of `text` (from 1) with a code span that tries to escape a
/// backtick with a backslash; lines in fenced blocks are code and skipped.
#[must_use]
pub fn escaped_backtick_line(text: &str) -> Option<(usize, &str)> {
    let mut fence: Option<String> = None;
    for (n, line) in (1..).zip(text.lines()) {
        let t = line.trim_start();
        let opens = ["```", "~~~"].iter().find(|f| t.starts_with(**f));
        match (&fence, opens) {
            (Some(f), _) => {
                if t.starts_with(f.as_str()) {
                    fence = None;
                }
            }
            (None, Some(f)) => {
                let c = f.chars().next().unwrap_or('`');
                fence = Some(t.chars().take_while(|&x| x == c).collect());
            }
            (None, None) => {
                if span_ends_in_backslash(line) {
                    return Some((n, line));
                }
            }
        }
    }
    None
}

impl Draft {
    /// Where the draft escapes a backtick inside a code span, which GitHub
    /// does not support: the place and the line, for the owner to fix.
    #[must_use]
    pub fn escaped_backtick(&self) -> Option<String> {
        if let Some((n, line)) = escaped_backtick_line(&self.body()) {
            return Some(format!("the review's body, line {n}: {line}"));
        }
        self.comments.iter().find_map(|c| {
            escaped_backtick_line(&c.body)
                .map(|(n, line)| format!("the comment at {}:{}, line {n}: {line}", c.path, c.line))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REVIEW: &str = "Head: abc\nVerdict: changes-requested\nSummary: The export drops rows.\nFindings:\n1. [high] src/export.rs:42: the last page is skipped. Trigger: 101 rows.\n   Consequence: one row lost.\n2. [low] The README still names the old flag.\n3. [medium] src/page.rs:7-9: off by one.\nGaps: CI not checked\n";

    fn parsed(text: &str) -> Draft {
        parse(text).unwrap_or_else(|e| unreachable!("{e}"))
    }

    #[test]
    fn findings_with_a_line_become_inline_comments() {
        let d = parsed(REVIEW);
        assert_eq!(d.event, Event::RequestChanges);
        assert_eq!(d.summary, "The export drops rows.");
        assert_eq!(
            d.comments,
            vec![
                Comment {
                    path: "src/export.rs".into(),
                    line: 42,
                    body:
                        "the last page is skipped. Trigger: 101 rows.\nConsequence: one row lost."
                            .into()
                },
                Comment {
                    path: "src/page.rs".into(),
                    line: 7,
                    body: "off by one.".into()
                },
            ]
        );
        assert_eq!(d.general, ["The README still names the old flag."]);
        assert!(!d.body().contains("CI not checked"), "gaps stay private");
    }

    #[test]
    fn the_rendered_draft_reads_back_the_same() {
        let d = parsed(REVIEW);
        let again = parsed(&d.render());
        assert_eq!(again, d);
    }

    #[test]
    fn an_approval_without_findings_posts_an_empty_body() {
        let d = parsed("Verdict: approve\nFindings:\nNone.\n");
        assert_eq!(d.event, Event::Approve);
        assert!(d.comments.is_empty() && d.general.is_empty());
        let p = d.github_payload("abc", "<!-- m -->");
        assert_eq!(p["event"], "APPROVE");
        assert_eq!(p["body"], "<!-- m -->");
        assert_eq!(p["commit_id"], "abc");
    }

    #[test]
    fn a_request_for_changes_never_posts_empty() {
        let d = parsed("Verdict: changes-requested\n");
        assert_eq!(
            d.github_payload("abc", "<!-- m -->")["body"],
            "request changes.\n\n<!-- m -->"
        );
    }

    #[test]
    fn the_owner_s_event_overrides_the_verdict() {
        let d = parsed("Verdict: changes-requested\nEvent: comment\n");
        assert_eq!(d.event, Event::Comment);
        let d = parsed("Event: approve\nVerdict: changes-requested\n");
        assert_eq!(d.event, Event::Approve);
    }

    #[test]
    fn a_review_without_a_verdict_or_with_an_odd_one_is_refused() {
        assert!(parse("Findings:\n1. a.rs:1: x\n").is_err());
        assert!(parse("Verdict: lgtm\n").is_err());
        assert!(parse("Event: merge\n").is_err());
    }

    #[test]
    fn earlier_points_are_classified() {
        let d = parsed(
            "Verdict: changes-requested\nEarlier points:\n1. fixed: last page skipped\n2. still open: README flag\n3. disputed: off by one\n4. unclear: ignored\nFindings:\n1. b.rs:3: new defect\n",
        );
        let statuses: Vec<PointStatus> = d.points.iter().map(|p| p.status).collect();
        assert_eq!(
            statuses,
            [
                PointStatus::Fixed,
                PointStatus::StillOpen,
                PointStatus::Disputed
            ]
        );
        assert_eq!(
            d.points.first().map(|p| p.text.as_str()),
            Some("last page skipped")
        );
        assert_eq!(d.comments.len(), 1);
        assert!(d.shown().contains("- disputed: off by one"));
    }

    #[test]
    fn odd_locations_stay_in_the_body() {
        let d = parsed(
            "Verdict: blocked\nFindings:\n1. see file a b.rs:3: x\n2. a.rs:0: y\n3. a.rs:z: w\n",
        );
        assert_eq!(d.event, Event::Comment);
        assert_eq!(d.comments, [] as [Comment; 0]);
        assert_eq!(d.general.len(), 3);
    }

    #[test]
    fn the_question_lists_each_inline_comment_with_its_line() {
        let shown = parsed(REVIEW).shown();
        assert!(shown.starts_with("Event: request changes\n"), "{shown}");
        assert!(shown.contains("Inline comments (2):"), "{shown}");
        assert!(shown.contains("- src/page.rs:7: off by one."), "{shown}");
        assert!(shown.contains("- The README still names the old flag."));
    }

    #[test]
    fn events_read_in_any_spelling() {
        assert_eq!(
            "Request-Changes".parse::<Event>().ok(),
            Some(Event::RequestChanges)
        );
        assert_eq!(Event::RequestChanges.github(), "REQUEST_CHANGES");
        assert!("merge".parse::<Event>().is_err());
    }

    #[test]
    fn a_backslash_escaped_backtick_in_a_code_span_is_refused() {
        let d = parsed(
            "Verdict: changes-requested\nFindings:\n1. [low] web/cart.ts:12: write `html\\`<p>${s}</p>\\`` so the price is escaped.\n",
        );
        let at = d.escaped_backtick().unwrap_or_default();
        assert!(
            at.starts_with("the comment at web/cart.ts:12, line 1: write `html\\`"),
            "{at}"
        );
        let body = parsed("Verdict: approve\nSummary: Use `a\\`b` here.\n");
        assert_eq!(
            body.escaped_backtick().as_deref(),
            Some("the review's body, line 1: Use `a\\`b` here.")
        );
    }

    #[test]
    fn a_double_backtick_span_with_padding_is_accepted() {
        let d = parsed(
            "Verdict: changes-requested\nFindings:\n1. [low] web/cart.ts:12: write `` html`<p>${s}</p>` `` so the price is escaped.\n",
        );
        assert_eq!(d.escaped_backtick(), None);
        assert_eq!(
            escaped_backtick_line("a longer run: ``` a``b ``` holds a double"),
            None
        );
    }

    #[test]
    fn a_fenced_block_is_accepted() {
        let text = "Like this:\n```ts\nconst row = html\\`<p>${s}</p>\\`;\n```\nand `done`.";
        assert_eq!(escaped_backtick_line(text), None);
        let tilde = "~~~\nx = `a\\`b`\n~~~";
        assert_eq!(escaped_backtick_line(tilde), None);
    }

    #[test]
    fn prose_escapes_and_paths_ending_in_a_backslash_are_not_spans_to_fix() {
        assert_eq!(escaped_backtick_line("a literal \\` in prose"), None);
        assert_eq!(
            escaped_backtick_line("the folder `C:\\acme\\` holds it"),
            None
        );
        assert_eq!(escaped_backtick_line(""), None);
        assert_eq!(
            escaped_backtick_line("ok\nthen `a\\`b`"),
            Some((2, "then `a\\`b`"))
        );
    }
}
