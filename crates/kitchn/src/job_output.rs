//! `kitchn job output`: follows what a task's running jobs write to their
//! logs, for the pane beside its cook ([`crate::jobs_pane`]) or any
//! terminal. It only reads: the job records and the logs they name.
//!
//! A log is text kitchn did not write: each line is shown whole, without
//! terminal escapes and with secrets redacted, a private key from its first
//! line to its last, and blank lines are left out.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Read as _, Seek as _, SeekFrom, Write};
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result};
use kitchn_core::{Home, TaskId};

use crate::jobs::{self, Job, JobId};

/// How often the jobs and their logs are looked at.
const POLL: Duration = Duration::from_secs(2);

/// The most of a log read in one look, and the longest line shown: a job
/// that writes faster has the start of what it wrote skipped.
const LOOK_BYTES: u64 = 64 * 1024;

/// What a job's name is followed by when some of its log was not shown.
const SKIPPED: &str = "(some output skipped)";

/// Whether a private key starts (`true`) or ends (`false`) at each of its
/// marks in `line`: the PEM header and footer, words between five dashes.
fn key_marks(line: &str) -> impl Iterator<Item = bool> {
    line.split("-----")
        .filter(|s| s.contains("PRIVATE KEY"))
        .filter_map(|s| match s.split(' ').next() {
            Some("BEGIN") => Some(true),
            Some("END") => Some(false),
            Some(_) | None => None,
        })
}

/// Where the reading of one log is.
#[derive(Debug, Default)]
struct Cursor {
    /// The next byte to read.
    at: u64,
    /// The first byte shown: a line that starts before it is only looked at
    /// for a private key that is still open there.
    shown_from: u64,
    /// The start of a line whose end is not written yet.
    partial: Vec<u8>,
    /// Inside a line too long to show: left out up to its end, since a cut
    /// could hide what marks a secret.
    too_long: bool,
    /// Inside a private key: nothing shows until its end.
    in_key: bool,
    /// The file last read, by device and inode.
    file: Option<(u64, u64)>,
    /// Its job's name was shown.
    named: bool,
}

impl Cursor {
    /// From byte `from` of a log, at the start of the next line unless a
    /// line starts there.
    fn from(from: u64) -> Self {
        let mut c = Self::default();
        c.jump(from);
        c
    }

    /// Shows from byte `to` on, reading from [`LOOK_BYTES`] before it,
    /// longer than any key: whether one is open at `to` is then known.
    fn jump(&mut self, to: u64) {
        self.at = to.saturating_sub(LOOK_BYTES);
        self.shown_from = to;
        self.partial.clear();
        self.too_long = false;
        self.in_key = false;
    }

    /// The lines `path` got since the last look, ready to show. A log that
    /// is missing has none; another file than before, or a shorter one, was
    /// replaced, and is read from its start.
    fn read(&mut self, path: &Path) -> std::io::Result<Vec<String>> {
        let mut file = match fs::File::open(path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let meta = file.metadata()?;
        if meta.is_dir() {
            return Err(std::io::ErrorKind::IsADirectory.into());
        }
        let len = meta.len();
        let id = (meta.dev(), meta.ino());
        let replaced = self.file.replace(id).is_some_and(|was| was != id);
        if replaced || len < self.at.max(self.shown_from) {
            self.jump(0);
        }
        let mut lines = Vec::new();
        if len.saturating_sub(self.at.max(self.shown_from)) > LOOK_BYTES {
            self.jump(len.saturating_sub(LOOK_BYTES));
            lines.push(SKIPPED.to_owned());
        }
        file.seek(SeekFrom::Start(self.at))?;
        let mut bytes = Vec::new();
        file.take(len.saturating_sub(self.at))
            .read_to_end(&mut bytes)?;
        for piece in bytes.split_inclusive(|b| matches!(b, b'\n' | b'\r')) {
            self.partial.extend_from_slice(piece);
            self.at = self.at.saturating_add(size(piece));
            if matches!(piece.last(), Some(b'\n' | b'\r')) {
                lines.extend(self.take_line());
            }
        }
        if size(&self.partial) > LOOK_BYTES {
            if !self.too_long {
                lines.push(SKIPPED.to_owned());
            }
            self.take_line();
            self.too_long = true;
        }
        Ok(lines)
    }

    /// The line read so far, without escapes and with secrets redacted;
    /// `None` for one that does not show: blank, before the first byte
    /// shown, the rest of one too long, or of a private key.
    fn take_line(&mut self) -> Option<String> {
        let bytes = std::mem::take(&mut self.partial);
        let early = self.at.saturating_sub(size(&bytes)) < self.shown_from;
        let line = jobs::plain(&String::from_utf8_lossy(&bytes));
        let rest = std::mem::take(&mut self.too_long);
        let hidden = early || rest || self.in_key;
        if let Some(starts) = key_marks(&line).last() {
            self.in_key = starts;
        }
        (!hidden && !line.trim().is_empty())
            .then(|| kitchn_core::redact(line.trim_end()).into_owned())
    }
}

/// How many bytes there are.
fn size(bytes: &[u8]) -> u64 {
    u64::try_from(bytes.len()).unwrap_or(u64::MAX)
}

/// How far a job's output was shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shown {
    /// There may be more: it runs, or its log could not be read.
    SoFar,
    /// All of it, and how the job ended.
    ToItsEnd,
}

/// Follows the jobs of one task.
struct Follower<'a> {
    home: &'a Home,
    owner: &'a TaskId,
    /// A job started from here on (seconds since 1970) shows even when it
    /// was over before the first look.
    since: Option<u64>,
    /// The jobs being followed.
    reading: BTreeMap<JobId, Cursor>,
    /// The jobs that ended: shown to their end, or over before this began.
    /// `None` until the first look.
    over: Option<BTreeSet<JobId>>,
    /// The job whose lines were last shown.
    shown: Option<JobId>,
    /// What could not be read at the last look: said once.
    trouble: Vec<String>,
}

impl<'a> Follower<'a> {
    const fn new(home: &'a Home, owner: &'a TaskId, since: Option<u64>) -> Self {
        Self {
            home,
            owner,
            since,
            reading: BTreeMap::new(),
            over: None,
            shown: None,
            trouble: Vec::new(),
        }
    }

    /// One look: what each job wrote since the last one, and how those that
    /// ended did. A job over before the first look is left out, unless it
    /// started since `since`; one that started and ended between two looks
    /// is shown.
    fn look(&mut self, out: &mut impl Write) -> Result<()> {
        let (all, mut trouble) = jobs::load_all(self.home)?;
        let first = self.over.is_none();
        let mut over = self.over.take().unwrap_or_default();
        let owner = self.owner;
        for job in all.iter().filter(|j| &j.owner == owner) {
            if over.contains(&job.id) {
                continue;
            }
            // Before its log is read: what it wrote last is then in it.
            let state = match jobs::state(job) {
                Ok(s) => Some(s),
                Err(e) => {
                    trouble.push(format!("job {}: {e:#}", job.id));
                    None
                }
            };
            let ended = state.and_then(jobs::end_words);
            let earlier = first && self.since.is_none_or(|since| job.started < since);
            // One whose log could not be read is looked at again.
            if (ended.is_some() && earlier)
                || self.show(job, ended.as_deref(), &mut trouble, out)? == Shown::ToItsEnd
            {
                over.insert(job.id);
            }
        }
        if first && self.reading.is_empty() {
            writeln!(
                out,
                "no job of {} runs; its next ones show here",
                self.owner
            )?;
        }
        self.over = Some(over);
        for why in trouble.iter().filter(|t| !self.trouble.contains(t)) {
            writeln!(out, "kitchn: {}", kitchn_core::redact(&jobs::plain(why)))?;
        }
        self.trouble = trouble;
        out.flush()?;
        Ok(())
    }

    /// Shows what `job` wrote since the last look, under its name when
    /// another job's lines came before, then how it `ended`, if it has and
    /// its log could be read to the end.
    fn show(
        &mut self,
        job: &Job,
        ended: Option<&str>,
        trouble: &mut Vec<String>,
        out: &mut impl Write,
    ) -> Result<Shown> {
        let cursor = self
            .reading
            .entry(job.id)
            .or_insert_with(|| Cursor::from(job.log_from));
        let mut lines = match cursor.read(&job.log) {
            Ok(lines) => lines,
            Err(e) => {
                trouble.push(format!("reading {}: {e}", job.log.display()));
                return Ok(Shown::SoFar);
            }
        };
        let started = !std::mem::replace(&mut cursor.named, true);
        if ended.is_some() {
            // Its last line may have no end.
            lines.extend(cursor.take_line());
            self.reading.remove(&job.id);
        }
        let name = jobs::plain(&job.name);
        let name = format!("job {} · {}", job.id, kitchn_core::redact(&name));
        if started || (!lines.is_empty() && self.shown != Some(job.id)) {
            writeln!(out, "── {name} ──")?;
            self.shown = Some(job.id);
        }
        for line in lines {
            writeln!(out, "{line}")?;
        }
        if let Some(how) = ended {
            writeln!(out, "── {name} {how} ──")?;
            self.shown = None;
            return Ok(Shown::ToItsEnd);
        }
        Ok(Shown::SoFar)
    }
}

/// Whether `task` is over: released, or its tab closed. A record that
/// cannot be read now does not say so.
fn is_over(home: &Home, task: &TaskId) -> bool {
    home.load(task)
        .is_ok_and(|m| !m.is_open() || m.extra_str("closed_at").is_some())
}

/// `kitchn job output [--task ID]`: follows the output of a task's running
/// jobs, and of those started from `since` on (seconds since 1970), until
/// it is interrupted or the task is over.
///
/// # Errors
/// When the owner is unknown, the jobs cannot be listed or the terminal is
/// gone.
pub fn run(task: Option<&str>, since: Option<u64>) -> Result<()> {
    let home = Home::from_env()?;
    let owner = jobs::owner(&home, task)?;
    let mut follower = Follower::new(&home, &owner, since);
    let mut out = std::io::stdout().lock();
    loop {
        follower
            .look(&mut out)
            .with_context(|| format!("following the jobs of {owner}"))?;
        if is_over(&home, &owner) {
            return Ok(());
        }
        std::thread::sleep(POLL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    struct House {
        tmp: tempfile::TempDir,
        home: Home,
        owner: TaskId,
    }

    impl House {
        fn new() -> Self {
            let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
            let home = Home::new(tmp.path().join("kr"));
            let owner = TaskId::new("shop-i7").unwrap_or_else(|e| unreachable!("{e}"));
            Self { tmp, home, owner }
        }

        fn log(&self, n: u32) -> PathBuf {
            self.tmp.path().join(format!("{n}.log"))
        }

        /// Records job `n` of `owner`, running (as this test's process)
        /// until [`House::ends`].
        fn job(&self, n: u32, owner: &str, log_from: u64) {
            let me = std::process::id();
            let started = jobs::seen(me)
                .ok()
                .flatten()
                .map_or_else(|| unreachable!("this process runs"), |s| s.start);
            let record = serde_json::json!({
                "id": n, "owner": owner, "name": format!("checks-{n}"),
                "command": ["just", "check"], "pid": me, "pgid": me,
                "started": started, "startedAt": "2026-12-24T00:00:00Z",
                "log": self.log(n), "cwd": self.tmp.path(),
                "exitFile": self.tmp.path().join(format!("{n}.exit")),
                "logFrom": log_from,
            });
            let dir = self.home.root().join("jobs");
            fs::create_dir_all(&dir).unwrap_or_else(|e| unreachable!("{e}"));
            fs::write(dir.join(format!("{n}.json")), record.to_string())
                .unwrap_or_else(|e| unreachable!("{e}"));
        }

        fn ends(&self, n: u32, code: i32) {
            fs::write(
                self.tmp.path().join(format!("{n}.exit")),
                format!("{code}\n"),
            )
            .unwrap_or_else(|e| unreachable!("{e}"));
        }

        fn writes(&self, n: u32, text: &str) {
            let mut f = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(self.log(n))
                .unwrap_or_else(|e| unreachable!("{e}"));
            f.write_all(text.as_bytes())
                .unwrap_or_else(|e| unreachable!("{e}"));
        }

        fn follower(&self) -> Follower<'_> {
            Follower::new(&self.home, &self.owner, None)
        }
    }

    fn look(f: &mut Follower<'_>) -> String {
        let mut out = Vec::new();
        f.look(&mut out).unwrap_or_else(|e| unreachable!("{e:#}"));
        String::from_utf8(out).unwrap_or_else(|e| unreachable!("{e}"))
    }

    #[test]
    fn a_running_job_is_followed_to_its_end() {
        let h = House::new();
        h.job(1, "shop-i7", 0);
        h.writes(1, "compiling\ntest a .");
        let mut f = h.follower();
        assert_eq!(look(&mut f), "── job 1 · checks-1 ──\ncompiling\n");
        assert_eq!(look(&mut f), "", "half a line waits for its end");
        h.writes(1, ".. ok\n\nlast words");
        h.ends(1, 2);
        assert_eq!(
            look(&mut f),
            "test a ... ok\nlast words\n── job 1 · checks-1 failed: exit 2 ──\n"
        );
        assert_eq!(look(&mut f), "", "its end is said once");
    }

    #[test]
    fn two_jobs_at_once_are_told_apart() {
        let h = House::new();
        h.job(1, "shop-i7", 0);
        h.job(2, "shop-i7", 0);
        h.writes(1, "one\n");
        h.writes(2, "two\n");
        let mut f = h.follower();
        assert_eq!(
            look(&mut f),
            "── job 1 · checks-1 ──\none\n── job 2 · checks-2 ──\ntwo\n"
        );
        h.writes(2, "two again\n");
        assert_eq!(look(&mut f), "two again\n");
        h.writes(1, "one again\n");
        assert_eq!(look(&mut f), "── job 1 · checks-1 ──\none again\n");
    }

    #[test]
    fn only_the_task_s_own_jobs_from_now_on_show() {
        let h = House::new();
        h.job(1, "shop-i7", 0);
        h.writes(1, "yesterday\n");
        h.ends(1, 0);
        h.job(2, "shop-i8", 0);
        h.writes(2, "another cook's\n");
        let mut f = h.follower();
        assert_eq!(
            look(&mut f),
            "no job of shop-i7 runs; its next ones show here\n"
        );
        // Started and ended between two looks: still shown.
        h.job(3, "shop-i7", 0);
        h.writes(3, "quick\n");
        h.ends(3, 0);
        assert_eq!(
            look(&mut f),
            "── job 3 · checks-3 ──\nquick\n── job 3 · checks-3 ended: exit 0 ──\n"
        );
    }

    #[test]
    fn a_log_cannot_drive_the_terminal_nor_show_a_secret() {
        let h = House::new();
        h.job(1, "shop-i7", 0);
        let token = format!("ghp_{}", "a1B2".repeat(9));
        h.writes(
            1,
            &format!("\x1b[2J\x1b]0;x\x07red\x1b[0m\r\nuse {token}\n"),
        );
        let shown = look(&mut h.follower());
        assert!(
            !shown.contains('\x1b') && !shown.contains('\x07'),
            "{shown:?}"
        );
        assert!(shown.contains("red\n"), "{shown:?}");
        assert!(!shown.contains(&token), "{shown:?}");
    }

    /// A PEM header or footer line, put together here so that no line of
    /// this file looks like a key to the check of what is landed.
    fn pem(words: &str) -> String {
        format!("-----{words}-----\n")
    }

    #[test]
    fn a_private_key_across_lines_never_shows() {
        let h = House::new();
        h.job(1, "shop-i7", 0);
        // A line too short for the redactor to tell on its own.
        h.writes(1, &format!("before\n{}c2hvcnQ\n", pem("BEGIN PRIVATE KEY")));
        let mut f = h.follower();
        let shown = look(&mut f);
        assert!(shown.contains("before\n") && shown.contains(kitchn_core::REDACTED));
        assert!(!shown.contains("c2hvcnQ"), "{shown}");
        // Its end comes at a later look; what follows it shows again.
        h.writes(1, &format!("Ym9keQ\n{}after\n", pem("END PRIVATE KEY")));
        assert_eq!(look(&mut f), "after\n");
        // A certificate is no secret and hides nothing after it.
        h.writes(1, &format!("{}next\n", pem("BEGIN CERTIFICATE")));
        assert!(look(&mut f).ends_with("next\n"));
        // Cut short by the end of its job.
        h.writes(1, &format!("{}c2hvcnQ", pem("BEGIN RSA PRIVATE KEY")));
        h.ends(1, 0);
        let shown = look(&mut f);
        assert!(!shown.contains("c2hvcnQ"), "{shown}");
        assert!(shown.ends_with("ended: exit 0 ──\n"), "{shown}");
    }

    #[test]
    fn a_key_open_where_the_job_starts_never_shows() {
        let h = House::new();
        let begin = pem("BEGIN PRIVATE KEY");
        let look_bytes = usize::try_from(LOOK_BYTES).unwrap_or(usize::MAX);
        // From the line after the header, and from inside the header.
        for (n, cut) in [(1, 0), (2, 9)] {
            // An earlier run's lines, more than are looked at.
            h.writes(n, &"earlier\n".repeat(look_bytes / 4));
            h.writes(n, &begin);
            let len = fs::metadata(h.log(n)).map_or(0, |m| m.len());
            h.job(n, "shop-i7", len - cut);
            h.writes(n, "c2hvcnQ\n");
        }
        let mut f = h.follower();
        assert_eq!(
            look(&mut f),
            "── job 1 · checks-1 ──\n── job 2 · checks-2 ──\n",
            "polled before the footer"
        );
        for n in [1, 2] {
            h.writes(n, &format!("Ym9keQ\n{}after\n", pem("END PRIVATE KEY")));
        }
        assert_eq!(
            look(&mut f),
            "── job 1 · checks-1 ──\nafter\n── job 2 · checks-2 ──\nafter\n"
        );
    }

    #[test]
    fn a_key_open_in_a_skipped_flood_never_shows() {
        let h = House::new();
        h.job(1, "shop-i7", 0);
        let look_bytes = usize::try_from(LOOK_BYTES).unwrap_or(usize::MAX);
        h.writes(1, &format!("early\n{}", pem("BEGIN PRIVATE KEY")));
        h.writes(1, &"c2hvcnQ\n".repeat(look_bytes / 8));
        let mut f = h.follower();
        assert_eq!(look(&mut f), format!("── job 1 · checks-1 ──\n{SKIPPED}\n"));
    }

    #[test]
    fn a_last_read_that_fails_is_tried_again_and_its_path_is_redacted() {
        let h = House::new();
        h.job(1, "shop-i7", 0);
        let path = h.home.root().join("jobs/1.json");
        let log = h.tmp.path().join("password=abc123");
        let record = fs::read_to_string(&path)
            .unwrap_or_else(|e| unreachable!("{e}"))
            .replace(&h.log(1).display().to_string(), &log.display().to_string());
        fs::write(&path, record).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(&log, "first\n").unwrap_or_else(|e| unreachable!("{e}"));
        let mut f = h.follower();
        assert_eq!(look(&mut f), "── job 1 · checks-1 ──\nfirst\n");
        // It ends, with a folder where its log was: a read that fails.
        let aside = h.tmp.path().join("aside");
        fs::write(&log, "first\nlast\n").unwrap_or_else(|e| unreachable!("{e}"));
        fs::rename(&log, &aside).unwrap_or_else(|e| unreachable!("{e}"));
        fs::create_dir(&log).unwrap_or_else(|e| unreachable!("{e}"));
        h.ends(1, 0);
        let said = look(&mut f);
        assert!(said.starts_with("kitchn: reading "), "{said}");
        assert!(!said.contains("abc123"), "{said}");
        assert_eq!(look(&mut f), "", "said once");
        fs::remove_dir(&log).unwrap_or_else(|e| unreachable!("{e}"));
        fs::rename(&aside, &log).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(look(&mut f), "last\n── job 1 · checks-1 ended: exit 0 ──\n");
        assert_eq!(look(&mut f), "");
    }

    #[test]
    fn a_secret_in_a_job_s_name_is_redacted() {
        let h = House::new();
        h.job(1, "shop-i7", 0);
        let path = h.home.root().join("jobs/1.json");
        let record = fs::read_to_string(&path)
            .unwrap_or_else(|e| unreachable!("{e}"))
            .replace("checks-1", "password=abc123");
        fs::write(&path, record).unwrap_or_else(|e| unreachable!("{e}"));
        h.ends(1, 0);
        let mut f = Follower::new(&h.home, &h.owner, Some(0));
        let shown = look(&mut f);
        assert!(shown.contains("── job 1 · password="), "{shown}");
        assert!(!shown.contains("abc123"), "{shown}");
    }

    #[test]
    fn a_job_over_before_the_first_look_shows_if_it_started_since() {
        let h = House::new();
        h.job(1, "shop-i7", 0);
        h.writes(1, "quick\n");
        h.ends(1, 0);
        let started = jobs::load_all(&h.home)
            .ok()
            .and_then(|(all, _)| all.first().map(|j| j.started))
            .unwrap_or_else(|| unreachable!("job 1 is recorded"));
        let mut f = Follower::new(&h.home, &h.owner, Some(started));
        let shown = look(&mut f);
        assert!(
            shown.starts_with(
                "── job 1 · checks-1 ──\nquick\n── job 1 · checks-1 ended: exit 0 ──\n"
            ),
            "{shown}"
        );
        assert_eq!(look(&mut f), "", "once");
        let mut later = Follower::new(&h.home, &h.owner, Some(started + 1));
        assert!(!look(&mut later).contains("quick"));
    }

    #[test]
    fn a_log_replaced_by_one_as_long_is_read_from_its_start() {
        let h = House::new();
        h.job(1, "shop-i7", 0);
        h.writes(1, "old line\n");
        let mut f = h.follower();
        look(&mut f);
        let new = h.tmp.path().join("new.log");
        for text in ["new line\n", "a longer new line\n"] {
            fs::write(&new, text).unwrap_or_else(|e| unreachable!("{e}"));
            fs::rename(&new, h.log(1)).unwrap_or_else(|e| unreachable!("{e}"));
            assert_eq!(look(&mut f), text);
        }
        assert_eq!(look(&mut f), "");
    }

    #[test]
    fn an_earlier_run_s_lines_and_a_cut_line_are_left_out() {
        let h = House::new();
        h.writes(1, "earlier\n");
        h.job(1, "shop-i7", 8);
        h.writes(1, "mine\n");
        assert_eq!(
            look(&mut h.follower()),
            "── job 1 · checks-1 ──\nmine\n",
            "a line starting where the job does is whole"
        );
        // Recorded inside a line: that line's end is not shown.
        h.job(1, "shop-i7", 3);
        assert_eq!(look(&mut h.follower()), "── job 1 · checks-1 ──\nmine\n");
    }

    #[test]
    fn a_flood_shows_only_its_end_and_an_endless_line_is_skipped() {
        let h = House::new();
        h.job(1, "shop-i7", 0);
        let look_bytes = usize::try_from(LOOK_BYTES).unwrap_or(usize::MAX);
        h.writes(1, &"early line\n".repeat(look_bytes / 11 + 1));
        h.writes(1, "the end\n");
        let mut f = h.follower();
        let shown = look(&mut f);
        assert!(shown.contains(SKIPPED), "{}", shown.len());
        assert!(shown.ends_with("early line\nthe end\n"));
        assert!(shown.len() < look_bytes + 200);
        h.writes(1, &"x".repeat(look_bytes));
        assert_eq!(look(&mut f), "");
        h.writes(1, "xx");
        assert_eq!(look(&mut f), format!("{SKIPPED}\n"));
        h.writes(1, "xx\nnext\n");
        assert_eq!(look(&mut f), "next\n", "the rest of the long line is cut");
    }

    #[test]
    fn a_replaced_or_missing_log_and_a_broken_record_do_not_end_it() {
        let h = House::new();
        h.job(1, "shop-i7", 0);
        let mut f = h.follower();
        assert_eq!(look(&mut f), "── job 1 · checks-1 ──\n", "no log yet");
        h.writes(1, "a first long line\n");
        assert_eq!(look(&mut f), "a first long line\n");
        fs::write(h.log(1), "new\n").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(look(&mut f), "new\n");
        fs::write(h.home.root().join("jobs/2.json"), "{").unwrap_or_else(|e| unreachable!("{e}"));
        let said = look(&mut f);
        assert!(
            said.starts_with("kitchn: ") && said.contains("2.json"),
            "{said}"
        );
        assert_eq!(look(&mut f), "", "said once");
    }

    #[test]
    fn a_task_is_over_once_released_or_closed_and_never_for_a_missing_record() {
        let h = House::new();
        assert!(!is_over(&h.home, &h.owner));
        let mut meta: kitchn_core::TaskMeta = serde_json::from_value(serde_json::json!({
            "id": "shop-i7", "role": "cook", "repo": "acme/shop", "root": "/src/shop",
            "agent": "claude",
        }))
        .unwrap_or_else(|e| unreachable!("{e}"));
        let save = |m: &kitchn_core::TaskMeta| {
            h.home.save(m).unwrap_or_else(|e| unreachable!("{e}"));
        };
        save(&meta);
        assert!(!is_over(&h.home, &h.owner));
        meta.extra
            .insert("closed_at".into(), "2026-12-24T00:00:00Z".into());
        save(&meta);
        assert!(is_over(&h.home, &h.owner));
        meta.extra.remove("closed_at");
        meta.released_at = Some("2026-12-24T00:00:00Z".into());
        save(&meta);
        assert!(is_over(&h.home, &h.owner));
    }
}
