//! Finding a Codex session kitchn started. Codex picks its own session id
//! and cannot be given one, so kitchn puts a tag in the first message and
//! looks for it in that message (Codex's first `UserMessage` item) in Codex's
//! rollouts:
//! `$CODEX_HOME/sessions/YYYY/MM/DD/rollout-<time>-<id>.jsonl` (default
//! `~/.codex`), whose first line is the session's `session_meta`.

use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::Deserialize;

use crate::refresh::SousContext;

/// At most this much of a rollout is read: the tag is in its first message,
/// after Codex's instructions.
const READ_LIMIT: u64 = 8 * 1024 * 1024;

/// A rollout's first line.
#[derive(Debug, Deserialize)]
struct FirstLine {
    #[serde(rename = "type")]
    kind: String,
    payload: SessionMeta,
}

/// The parts of `session_meta` kitchn reads.
#[derive(Debug, Deserialize)]
struct SessionMeta {
    id: String,
    cwd: PathBuf,
    /// `"cli"` for an interactive session; `"exec"`, or an object for a
    /// subagent, otherwise.
    #[serde(default)]
    source: serde_json::Value,
}

/// Codex's sessions folder: `$CODEX_HOME/sessions`, else `~/.codex/sessions`.
pub fn sessions_dir() -> Option<PathBuf> {
    let codex_home = std::env::var_os("CODEX_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".codex")))?;
    Some(codex_home.join("sessions"))
}

/// The id of the interactive Codex session started in `cwd` whose first
/// message holds `tag`, among the rollouts written since `since` (with a
/// minute of slack). `None` when there is none, it is not readable yet, or
/// several match: kitchn then cannot tell which is its own.
pub fn find(sessions: &Path, cwd: &Path, tag: &str, since: SystemTime) -> Option<String> {
    if tag.is_empty() {
        return None;
    }
    let since = since.checked_sub(Duration::from_mins(1)).unwrap_or(since);
    let mut found = rollouts(sessions)
        .into_iter()
        .filter(|p| {
            fs::metadata(p)
                .and_then(|m| m.modified())
                .is_ok_and(|t| t >= since)
        })
        .filter_map(|p| session_with_tag(&p, cwd, tag));
    match (found.next(), found.next()) {
        (Some(id), None) => Some(id),
        (None | Some(_), _) => None,
    }
}

/// Whether Codex still has session `id` (`rollout-<time>-<id>.jsonl`) and
/// it is still the one kitchn found: interactive, in `cwd`, with `tag` in
/// its first message.
pub fn confirm(sessions: &Path, id: &str, cwd: &Path, tag: &str) -> bool {
    let suffix = format!("-{id}.jsonl");
    !id.is_empty()
        && !tag.is_empty()
        && rollouts(sessions).iter().any(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with(&suffix))
                && session_with_tag(p, cwd, tag).as_deref() == Some(id)
        })
}

/// How full the context of session `id` is, from the last token count in
/// its rollout; `None` when Codex has no such session or it has not said.
pub fn context(sessions: &Path, id: &str) -> Option<SousContext> {
    let suffix = format!("-{id}.jsonl");
    let path = rollouts(sessions).into_iter().find(|p| {
        p.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.ends_with(&suffix))
    })?;
    context_in(&crate::hook::tail_of(path.to_str()?))
}

/// The last token count in a rollout's `lines`: the tokens of Codex's
/// latest request and its model's window.
fn context_in(lines: &str) -> Option<SousContext> {
    lines
        .lines()
        .rev()
        .filter(|l| l.contains("\"token_count\""))
        .find_map(|l| {
            let count: TokenCount = serde_json::from_str(l).ok()?;
            let info = count.payload.info?;
            Some(SousContext {
                tokens: Some(info.last_token_usage.total_tokens),
                size: Some(info.model_context_window?),
                percent: None,
                at: Some(count.timestamp),
            })
        })
}

/// A rollout's token count, the parts kitchn reads of its context.
#[derive(Debug, Deserialize)]
struct TokenCount {
    timestamp: String,
    payload: TokenPayload,
}

#[derive(Debug, Deserialize)]
struct TokenPayload {
    #[serde(default)]
    info: Option<TokenInfo>,
}

#[derive(Debug, Deserialize)]
struct TokenInfo {
    last_token_usage: LastUsage,
    #[serde(default)]
    model_context_window: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct LastUsage {
    total_tokens: u64,
}

/// Every `rollout-*.jsonl` under `sessions/YYYY/MM/DD/`.
fn rollouts(sessions: &Path) -> Vec<PathBuf> {
    let children = |dir: &Path| -> Vec<PathBuf> {
        fs::read_dir(dir)
            .map(|it| it.filter_map(Result::ok).map(|e| e.path()).collect())
            .unwrap_or_default()
    };
    children(sessions)
        .iter()
        .flat_map(|year| children(year))
        .flat_map(|month| children(&month))
        .flat_map(|day| children(&day))
        .filter(|p| {
            p.extension().is_some_and(|e| e == "jsonl")
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("rollout-"))
        })
        .collect()
}

/// The session id of the rollout at `path` when it is an interactive session
/// in `cwd` that holds `tag`.
fn session_with_tag(path: &Path, cwd: &Path, tag: &str) -> Option<String> {
    let mut bytes = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(READ_LIMIT)
        .read_to_end(&mut bytes)
        .ok()?;
    let text = String::from_utf8_lossy(&bytes);
    parse_session(&text, cwd, tag)
}

/// [`session_with_tag`] on a rollout's text.
fn parse_session(text: &str, cwd: &Path, tag: &str) -> Option<String> {
    let (first, rest) = text.split_once('\n')?;
    let line: FirstLine = serde_json::from_str(first).ok()?;
    let meta = line.payload;
    let ours = line.kind == "session_meta"
        && meta.source.as_str() == Some("cli")
        && meta.cwd == cwd
        && first_message(rest).is_some_and(|m| m.contains(tag));
    // The id becomes an argument of `codex resume`: only a real UUID passes.
    (ours && uuid::Uuid::parse_str(&meta.id).is_ok()).then_some(meta.id)
}

/// The text of a rollout's first user message (its first completed
/// `UserMessage` item): what kitchn sent, without Codex's own context.
fn first_message(lines: &str) -> Option<String> {
    lines
        .lines()
        // Most lines are large and of other kinds: parse only candidates.
        .filter(|l| l.contains("\"UserMessage\""))
        .find_map(|l| {
            let v: serde_json::Value = serde_json::from_str(l).ok()?;
            let item = v.pointer("/payload/item")?;
            let is_message = v.get("type")?.as_str()? == "event_msg"
                && v.pointer("/payload/type")?.as_str()? == "item_completed"
                && item.get("type")?.as_str()? == "UserMessage";
            is_message.then(|| {
                item.get("content")
                    .and_then(serde_json::Value::as_array)
                    .map(|parts| {
                        parts
                            .iter()
                            .filter_map(|p| p.get("text")?.as_str())
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                    .unwrap_or_default()
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "01a288c0-9a5f-7230-a261-ac4276efc766";
    const TAG: &str = "kitchn-sous 5b0f8d2e-0000-4000-8000-000000000001";

    /// A rollout as Codex 0.177 writes it, cut to what matters: Codex's
    /// context as a user item, then the first message as a `UserMessage`.
    fn rollout(id: &str, cwd: &str, source: &serde_json::Value, message: &str) -> String {
        let meta = serde_json::json!({
            "timestamp": "2026-12-18T10:44:14.557Z",
            "ordinal": 0,
            "type": "session_meta",
            "payload": {
                "session_id": id, "id": id, "cwd": cwd,
                "originator": "codex-tui", "cli_version": "0.177.4",
                "source": source,
                "base_instructions": { "text": "You are Codex." }
            }
        });
        let context = serde_json::json!({
            "type": "response_item",
            "payload": { "type": "message", "role": "user",
                "content": [{ "type": "input_text", "text": "# AGENTS.md instructions" }] }
        });
        let item = serde_json::json!({
            "type": "event_msg",
            "payload": { "type": "item_completed", "thread_id": id,
                "item": { "type": "UserMessage", "id": "m1",
                    "content": [{ "type": "text", "text": message }] } }
        });
        format!("{meta}\n{context}\n{item}\n")
    }

    /// `text` with a later message holding `extra` (a tool output, say).
    fn then(text: &str, extra: &str) -> String {
        let later = serde_json::json!({
            "type": "event_msg",
            "payload": { "type": "item_completed",
                "item": { "type": "UserMessage", "id": "m2",
                    "content": [{ "type": "text", "text": extra }] } }
        });
        format!("{text}{later}\n")
    }

    fn cli() -> serde_json::Value {
        serde_json::json!("cli")
    }

    #[test]
    fn the_context_is_the_last_token_count_with_a_window() {
        let count = |at: &str, info: &str| {
            format!(
                r#"{{"timestamp":"{at}","type":"event_msg","payload":{{"type":"token_count","info":{info},"rate_limits":null}}}}"#
            )
        };
        let info = |used: u32| {
            format!(
                r#"{{"total_token_usage":{{"total_tokens":2402662}},"last_token_usage":{{"input_tokens":1,"total_tokens":{used}}},"model_context_window":258400}}"#
            )
        };
        let log = [
            "cut off in the middle\"}}".to_owned(),
            count("2026-12-22T14:00:00.000Z", &info(1000)),
            count("2026-12-22T14:44:39.937Z", &info(129_200)),
            // Codex sends one with its limits alone.
            count("2026-12-22T14:44:40.000Z", "null"),
            r#"{"timestamp":"t","type":"event_msg","payload":{"type":"agent_message"}}"#.to_owned(),
        ]
        .join("\n");
        let c = context_in(&log).unwrap_or_else(|| unreachable!("no context"));
        assert_eq!((c.tokens, c.share()), (Some(129_200), Some(50.0)));
        assert_eq!(c.at.as_deref(), Some("2026-12-22T14:44:39.937Z"));
        assert_eq!(context_in(""), None);
        assert_eq!(context_in(&count("t", "null")), None);
    }

    #[test]
    fn the_context_is_read_from_the_named_session_only() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let day = tmp.path().join("2026").join("12").join("22");
        fs::create_dir_all(&day).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(
            day.join("rollout-2026-12-22T10-00-03-abc.jsonl"),
            r#"{"timestamp":"t","payload":{"info":{"last_token_usage":{"total_tokens":5},"model_context_window":10},"type":"token_count"}}"#,
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(context(tmp.path(), "abc").and_then(|c| c.tokens), Some(5));
        assert_eq!(context(tmp.path(), "abd"), None);
    }

    #[test]
    fn finds_the_interactive_session_with_the_tag() {
        let text = rollout(ID, "/r/eu", &cli(), &format!("# brief\n\n({TAG})"));
        assert_eq!(
            parse_session(&text, Path::new("/r/eu"), TAG).as_deref(),
            Some(ID)
        );
    }

    #[test]
    fn other_sessions_are_not_ours() {
        let msg = format!("({TAG})");
        let cwd = Path::new("/r/eu");
        assert_eq!(
            parse_session(&rollout(ID, "/r/other", &cli(), &msg), cwd, TAG),
            None,
            "another folder"
        );
        assert_eq!(
            parse_session(&rollout(ID, "/r/eu", &cli(), "no tag"), cwd, TAG),
            None,
            "no tag"
        );
        let read_later = then(&rollout(ID, "/r/eu", &cli(), "hello"), &msg);
        assert_eq!(
            parse_session(&read_later, cwd, TAG),
            None,
            "the tag only seen later, in another session's output"
        );
        let exec = serde_json::json!("exec");
        let sub = serde_json::json!({ "subagent": { "other": "guardian" } });
        for source in [exec, sub] {
            assert_eq!(
                parse_session(&rollout(ID, "/r/eu", &source, &msg), cwd, TAG),
                None,
                "{source}"
            );
        }
    }

    #[test]
    fn an_odd_id_or_line_is_refused() {
        let msg = format!("({TAG})");
        let cwd = Path::new("/r/eu");
        assert_eq!(
            parse_session(&rollout("--last", "/r/eu", &cli(), &msg), cwd, TAG),
            None
        );
        assert_eq!(parse_session("not json\n", cwd, TAG), None);
        assert_eq!(parse_session("", cwd, TAG), None);
    }

    fn write(dir: &Path, day: &str, name: &str, text: &str) {
        let d = dir.join(day);
        fs::create_dir_all(&d).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(d.join(name), text).unwrap_or_else(|e| unreachable!("{e}"));
    }

    #[test]
    fn find_walks_the_day_folders_and_refuses_two_matches() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let other = "01a288c0-9e0e-7512-a4ab-b4dc368cb8f7";
        let msg = format!("({TAG})");
        write(
            tmp.path(),
            "2026/12/18",
            &format!("rollout-2026-12-18T05-44-14-{ID}.jsonl"),
            &rollout(ID, "/r/eu", &cli(), &msg),
        );
        write(
            tmp.path(),
            "2026/12/19",
            &format!("rollout-2026-12-19T01-00-00-{other}.jsonl"),
            &rollout(other, "/r/eu", &cli(), "unrelated"),
        );
        write(tmp.path(), "2026/12/18", "notes.txt", &msg);
        let an_hour_ago = SystemTime::now()
            .checked_sub(Duration::from_hours(1))
            .unwrap_or(SystemTime::UNIX_EPOCH);
        let eu = Path::new("/r/eu");
        assert_eq!(find(tmp.path(), eu, TAG, an_hour_ago).as_deref(), Some(ID));
        assert!(confirm(tmp.path(), ID, eu, TAG));
        assert!(
            !confirm(tmp.path(), other, eu, TAG),
            "no tag in its first message"
        );
        assert!(
            !confirm(tmp.path(), ID, Path::new("/two/eu"), TAG),
            "another checkout"
        );
        assert!(!confirm(
            tmp.path(),
            "01a288c0-0000-7000-8000-000000000000",
            eu,
            TAG
        ));
        assert!(!confirm(tmp.path(), "", eu, TAG) && !confirm(tmp.path(), ID, eu, ""));
        let tomorrow = SystemTime::now() + Duration::from_hours(24);
        assert_eq!(
            find(tmp.path(), eu, TAG, tomorrow),
            None,
            "rollouts older than the start are skipped"
        );
        assert_eq!(find(tmp.path(), eu, "", an_hour_ago), None);
        assert_eq!(find(&tmp.path().join("none"), eu, TAG, an_hour_ago), None);
        write(
            tmp.path(),
            "2026/12/19",
            "rollout-2026-12-19T02-00-00-01a288c0-1111-7000-8000-000000000002.jsonl",
            &rollout(
                "01a288c0-1111-7000-8000-000000000002",
                "/r/eu",
                &cli(),
                &msg,
            ),
        );
        assert_eq!(
            find(tmp.path(), eu, TAG, an_hour_ago),
            None,
            "two sessions with the tag: kitchn cannot tell which is its own"
        );
    }
}
