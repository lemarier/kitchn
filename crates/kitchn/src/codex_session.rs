//! Finding a Codex session kitchn started. Codex picks its own session id
//! and cannot be given one, so kitchn puts a tag in the first message and
//! looks for it in Codex's rollouts:
//! `$CODEX_HOME/sessions/YYYY/MM/DD/rollout-<time>-<id>.jsonl` (default
//! `~/.codex`), whose first line is the session's `session_meta`.

use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::Deserialize;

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

/// The id of the interactive Codex session started in `cwd` whose rollout
/// holds `tag`, among the rollouts written since `since` (with a minute of
/// slack). `None` when there is none, or it is not readable yet.
pub fn find(sessions: &Path, cwd: &Path, tag: &str, since: SystemTime) -> Option<String> {
    if tag.is_empty() {
        return None;
    }
    let since = since.checked_sub(Duration::from_mins(1)).unwrap_or(since);
    let mut found: Vec<(PathBuf, String)> = rollouts(sessions)
        .into_iter()
        .filter(|p| {
            fs::metadata(p)
                .and_then(|m| m.modified())
                .is_ok_and(|t| t >= since)
        })
        .filter_map(|p| {
            let id = session_with_tag(&p, cwd, tag)?;
            Some((p, id))
        })
        .collect();
    // Rollout names start with their time: the earliest is the one kitchn started.
    found.sort();
    found.into_iter().next().map(|(_, id)| id)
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
        && rest.contains(tag);
    // The id becomes an argument of `codex resume`: only a real UUID passes.
    (ours && uuid::Uuid::parse_str(&meta.id).is_ok()).then_some(meta.id)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "01a288c0-9a5f-7230-a261-ac4276efc766";
    const TAG: &str = "kitchn-sous 5b0f8d2e-0000-4000-8000-000000000001";

    /// A rollout as Codex 0.177 writes it, cut to what matters.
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
        let user = serde_json::json!({
            "type": "response_item",
            "payload": { "type": "message", "role": "user",
                "content": [{ "type": "input_text", "text": message }] }
        });
        format!("{meta}\n{user}\n")
    }

    fn cli() -> serde_json::Value {
        serde_json::json!("cli")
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
    fn find_walks_the_day_folders_and_takes_the_earliest() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let later = "01a288c0-9e0e-7512-a4ab-b4dc368cb8f7";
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
            &format!("rollout-2026-12-19T01-00-00-{later}.jsonl"),
            &rollout(later, "/r/eu", &cli(), &msg),
        );
        write(tmp.path(), "2026/12/18", "notes.txt", &msg);
        let an_hour_ago = SystemTime::now()
            .checked_sub(Duration::from_hours(1))
            .unwrap_or(SystemTime::UNIX_EPOCH);
        assert_eq!(
            find(tmp.path(), Path::new("/r/eu"), TAG, an_hour_ago).as_deref(),
            Some(ID)
        );
        let tomorrow = SystemTime::now() + Duration::from_hours(24);
        assert_eq!(
            find(tmp.path(), Path::new("/r/eu"), TAG, tomorrow),
            None,
            "rollouts older than the start are skipped"
        );
        assert_eq!(find(tmp.path(), Path::new("/r/eu"), "", an_hour_ago), None);
        assert_eq!(
            find(
                &tmp.path().join("none"),
                Path::new("/r/eu"),
                TAG,
                an_hour_ago
            ),
            None
        );
    }
}
