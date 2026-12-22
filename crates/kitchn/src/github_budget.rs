//! One budget a GitHub account, shared by every kitchn process: GitHub
//! counts calls by account, not by who makes them. When it refuses one for
//! its rate, no kitchn command calls as that account until the time GitHub
//! gave has come, and the board and `kitchn ci` say so. The tick's own reads
//! also stop short of the end, so what is left goes to what people run.
//!
//! `github/budget/<account>.json` holds it. A call already under way when
//! another is refused still ends; nothing new starts.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::Duration;

use anyhow::{Context, Result};
use kitchn_core::{Home, valid_login};
use serde::{Deserialize, Serialize};

use crate::util::now_secs;

/// The first pause when GitHub does not say how long, doubled at each
/// refusal after it: what GitHub asks for its secondary limits.
const FIRST_PAUSE: u64 = 60;

/// The longest pause kitchn picks itself: GitHub's limits start over
/// within the hour.
const LONGEST_OWN: u64 = 3600;

/// The longest pause taken from an answer: a time further off is not one
/// GitHub gives.
const LONGEST: u64 = 24 * 3600;

/// The share of an hour's calls the tick leaves alone: a tenth.
const RESERVE: u64 = 10;

/// The house whose budgets this process keeps, set once at the start.
/// Unset (unit tests), calls are neither held back nor counted.
static HOUSE: OnceLock<Home> = OnceLock::new();

/// Keeps this process's budgets in `home`.
pub fn keep_in(home: Home) {
    // A second call would name the same home: main makes the only one.
    let _ = HOUSE.set(home);
}

/// A GitHub account as the budgets name it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account(String);

impl Account {
    /// The account `login`, whatever its case; `None` when it is no login.
    #[must_use]
    pub fn login(login: &str) -> Option<Self> {
        valid_login(login).then(|| Self(login.to_ascii_lowercase()))
    }

    /// The account `gh` runs as: a kitchn wrapper's own
    /// (`<home>/gh/<login>/gh`), else gh's active one.
    fn of(home: &Home, gh: &Path) -> Self {
        let wrapped = |p: &Path| {
            let dir = p.strip_prefix(home.root().join("gh")).ok()?.parent()?;
            Self::login(dir.to_str()?)
        };
        // A bare name is found on PATH, which may lead to a wrapper.
        let found = if gh.components().count() == 1 {
            on_path(gh)
        } else {
            None
        };
        wrapped(found.as_deref().unwrap_or(gh)).unwrap_or_else(|| active().clone())
    }
}

impl fmt::Display for Account {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0.as_str() {
            UNKNOWN => f.write_str("gh's active account"),
            login => f.write_str(login),
        }
    }
}

/// The name of an account kitchn cannot tell; no login holds `_`.
const UNKNOWN: &str = "_active";

/// The first `program` on PATH.
fn on_path(program: &Path) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|d| d.join(program))
        .find(|p| p.is_file())
}

/// gh's active account, asked once a process: gh reads its own settings
/// for it, not GitHub. A token in the environment may be anyone's.
fn active() -> &'static Account {
    static ACTIVE: OnceLock<Account> = OnceLock::new();
    ACTIVE.get_or_init(|| {
        let given = ["GH_TOKEN", "GITHUB_TOKEN"]
            .iter()
            .any(|v| std::env::var_os(v).is_some_and(|t| !t.is_empty()));
        if given {
            return Account(UNKNOWN.into());
        }
        kitchn_core::child::output(
            Command::new("gh").args(["config", "get", "user", "--host", "github.com"]),
            Duration::from_secs(10),
        )
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| Account::login(String::from_utf8_lossy(&o.stdout).trim()))
        .unwrap_or_else(|| Account(UNKNOWN.into()))
    })
}

/// Who a call is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Use {
    /// A command someone ran.
    Command,
    /// The status every reader shares ([`crate::github_status`]), which
    /// leaves the last tenth of the hour's calls.
    Status,
}

/// Why no call is made.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Reason {
    /// The hour's calls are used up.
    UsedUp,
    /// Too many in too short a time.
    TooFast,
    /// The tick stops early: few are left.
    Low,
}

impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::UsedUp => "its rate limit is used up",
            Self::TooFast => "GitHub asked for fewer calls",
            Self::Low => "under a tenth of its rate limit is left, kept for what you run",
        })
    }
}

/// A time without calls.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Pause {
    /// Until when, in seconds since 1970.
    until: u64,
    reason: Reason,
}

/// What is left of an hour's GraphQL points.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Quota {
    limit: u64,
    remaining: u64,
    /// When they are whole again.
    reset: u64,
}

/// An account's budget.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct Budget {
    quota: Option<Quota>,
    pause: Option<Pause>,
    /// Refusals in a row.
    refusals: u32,
}

impl Budget {
    /// What keeps a call for `what` from being made at `now`.
    fn holds(&self, what: Use, now: u64) -> Option<Pause> {
        if let Some(p) = self.pause.filter(|p| p.until > now) {
            return Some(p);
        }
        let low = self
            .quota
            .filter(|q| q.reset > now && q.remaining < q.limit / RESERVE);
        match (what, low) {
            (Use::Status, Some(q)) => Some(Pause {
                until: q.reset,
                reason: Reason::Low,
            }),
            (Use::Status, None) | (Use::Command, _) => None,
        }
    }

    /// GitHub refused a call at `now`: no other until the time it gave,
    /// else for a minute, doubled at each refusal in a row. A pause never
    /// gets shorter.
    fn refused(&mut self, r: Refusal, now: u64) {
        let until = r.until.map_or_else(
            || {
                let doubled = 1_u64.checked_shl(self.refusals).unwrap_or(u64::MAX);
                now.saturating_add(FIRST_PAUSE.saturating_mul(doubled).min(LONGEST_OWN))
            },
            |until| until.clamp(now.saturating_add(1), now.saturating_add(LONGEST)),
        );
        self.refusals = self.refusals.saturating_add(1);
        if self.pause.is_none_or(|p| p.until < until) {
            self.pause = Some(Pause {
                until,
                reason: r.reason,
            });
        }
    }

    /// GitHub answered a call at `now`. One sent before a pause may answer
    /// during it, which does not end it.
    fn answered(&mut self, quota: Option<Quota>, now: u64) {
        if quota.is_some() {
            self.quota = quota;
        }
        if self.pause.is_none_or(|p| p.until <= now) {
            self.pause = None;
            self.refusals = 0;
        }
    }
}

/// GitHub refusing a call for its rate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Refusal {
    /// When it takes calls again, when it said.
    until: Option<u64>,
    reason: Reason,
}

impl Refusal {
    /// The refusal in what `gh` printed on stderr, if it is one. A 403 is
    /// also how GitHub says "not allowed": only its words tell them apart.
    fn in_text(text: &str) -> Option<Self> {
        let text = text.to_ascii_lowercase();
        let has = |w: &str| text.contains(w);
        let reason = if has("secondary rate limit") || has("abuse detection") {
            Reason::TooFast
        } else if has("rate limit") || has("rate_limited") {
            Reason::UsedUp
        } else if has("http 429") {
            Reason::TooFast
        } else {
            return None;
        };
        Some(Self {
            until: None,
            reason,
        })
    }
}

/// An answer `gh api -i` printed: its status, headers and body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Heard<'a> {
    status: Option<u16>,
    headers: Vec<(String, &'a str)>,
    /// The answer itself.
    pub body: &'a str,
}

impl<'a> Heard<'a> {
    /// Splits `text`. Without a status line it is all body.
    #[must_use]
    pub fn read(text: &'a str) -> Self {
        if !text.starts_with("HTTP/") {
            return Self {
                status: None,
                headers: Vec::new(),
                body: text,
            };
        }
        let mut rest = text;
        let mut next = || {
            let (line, after) = rest.split_once('\n').unwrap_or((rest, ""));
            rest = after;
            line.trim_end_matches('\r')
        };
        let status = next().split(' ').nth(1).and_then(|s| s.parse().ok());
        let mut headers = Vec::new();
        loop {
            let line = next();
            if line.is_empty() {
                break;
            }
            if let Some((name, value)) = line.split_once(':') {
                headers.push((name.to_ascii_lowercase(), value.trim()));
            }
        }
        Self {
            status,
            headers,
            body: rest,
        }
    }

    fn number(&self, header: &str) -> Option<u64> {
        self.headers
            .iter()
            .find(|(n, _)| n == header)
            .and_then(|(_, v)| v.parse().ok())
    }

    fn quota(&self) -> Option<Quota> {
        Some(Quota {
            limit: self.number("x-ratelimit-limit")?,
            remaining: self.number("x-ratelimit-remaining")?,
            reset: self.number("x-ratelimit-reset")?,
        })
    }

    /// The refusal this answer is at `now`, if it is one: 429, Retry-After,
    /// or an error that comes with nothing left or speaks of the rate
    /// limit; `stderr` is what gh said of it. GraphQL's are 200s.
    fn refusal(&self, stderr: &str, now: u64) -> Option<Refusal> {
        let after = self
            .number("retry-after")
            .map(|secs| now.saturating_add(secs));
        let said = Refusal::in_text(stderr);
        let spent = self.quota().filter(|q| q.remaining == 0).map(|q| q.reset);
        match self.status {
            Some(429) => {}
            Some(403) if after.is_some() || spent.is_some() || said.is_some() => {}
            Some(s) if !(200..300).contains(&s) && after.is_some() => {}
            Some(_) | None if said.is_some() => {}
            Some(_) | None => return None,
        }
        let reason = match (after, spent, said) {
            (None, Some(_), _) => Reason::UsedUp,
            (None, None, Some(r)) => r.reason,
            (Some(_), _, _) | (None, None, None) => Reason::TooFast,
        };
        Some(Refusal {
            until: after.or(spent),
            reason,
        })
    }
}

/// Calls held back, as commands and the board say it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paused {
    account: Account,
    pause: Pause,
    /// When this was looked up.
    now: u64,
}

impl fmt::Display for Paused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let minutes = self.pause.until.saturating_sub(self.now).div_ceil(60);
        write!(
            f,
            "GitHub calls as {} are paused for {minutes} min: {}",
            self.account, self.pause.reason
        )
    }
}

impl std::error::Error for Paused {}

/// An account's budget file.
struct Ledger {
    account: Account,
    path: PathBuf,
}

impl Ledger {
    fn new(home: &Home, account: Account) -> Self {
        let path = folder(home).join(format!("{}.json", account.0));
        Self { account, path }
    }

    /// The budget; a new one when there is none or it does not read,
    /// which is said: the next answer writes it again.
    fn load(&self) -> Result<Budget> {
        match fs::read_to_string(&self.path) {
            Ok(text) => Ok(serde_json::from_str(&text).unwrap_or_else(|e| {
                crate::human::warn(&format!("{} does not read ({e})", self.path.display()));
                Budget::default()
            })),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Budget::default()),
            Err(e) => Err(e).with_context(|| format!("reading {}", self.path.display())),
        }
    }

    /// Changes the budget under its lock, writing it only when it changed.
    fn change(&self, change: impl FnOnce(&mut Budget)) -> Result<Budget> {
        let _lock = crate::github_status::lock(&self.path)?;
        let before = self.load()?;
        let mut after = before.clone();
        change(&mut after);
        if after != before {
            crate::github_status::replace(&self.path, &after)?;
        }
        Ok(after)
    }

    /// Whether a call for `what` may be made at `now`.
    fn check(&self, what: Use, now: u64) -> Result<()> {
        match self.load()?.holds(what, now) {
            None => Ok(()),
            Some(pause) => Err(self.paused(pause, now).into()),
        }
    }

    /// Notes what GitHub said to a call at `now`: an error when it was a
    /// refusal.
    fn heard(&self, refusal: Option<Refusal>, quota: Option<Quota>, now: u64) -> Result<()> {
        let Some(refusal) = refusal else {
            self.change(|b| b.answered(quota, now))?;
            return Ok(());
        };
        let budget = self.change(|b| {
            if quota.is_some() {
                b.quota = quota;
            }
            b.refused(refusal, now);
        })?;
        match budget.pause {
            Some(pause) => Err(self.paused(pause, now).into()),
            None => Ok(()),
        }
    }

    fn paused(&self, pause: Pause, now: u64) -> Paused {
        Paused {
            account: self.account.clone(),
            pause,
            now,
        }
    }
}

/// Where the budgets are.
fn folder(home: &Home) -> PathBuf {
    home.root().join("github").join("budget")
}

/// The budget of the account `gh` runs as; `None` when this process keeps
/// none ([`keep_in`]).
fn ledger(gh: &Path) -> Option<Ledger> {
    let home = HOUSE.get()?;
    Some(Ledger::new(home, Account::of(home, gh)))
}

/// Makes `call`, a run of `gh`, unless its account is paused; when GitHub
/// refuses it for its rate, the account is.
///
/// # Errors
/// [`Paused`] when no call was made; `call`'s own error otherwise.
pub fn guarded<T>(gh: &Path, call: impl FnOnce() -> Result<T>) -> Result<T> {
    guarded_by(ledger(gh).as_ref(), call)
}

/// [`guarded`] for a call made as `account` with its token.
///
/// # Errors
/// As [`guarded`]'s.
pub fn guarded_as<T>(account: &Account, call: impl FnOnce() -> Result<T>) -> Result<T> {
    let ledger = HOUSE.get().map(|h| Ledger::new(h, account.clone()));
    guarded_by(ledger.as_ref(), call)
}

fn guarded_by<T>(ledger: Option<&Ledger>, call: impl FnOnce() -> Result<T>) -> Result<T> {
    let Some(ledger) = ledger else { return call() };
    ledger.check(Use::Command, now_secs())?;
    let done = call();
    let refusal = match &done {
        Ok(_) => None,
        Err(e) => match Refusal::in_text(&format!("{e:#}")) {
            // Another failure says nothing about the rate.
            None => return done,
            refusal => refusal,
        },
    };
    match (ledger.heard(refusal, None, now_secs()), done) {
        (Ok(()), done) => done,
        // Noted; the call's own error says what GitHub said.
        (Err(e), done) if e.is::<Paused>() => done,
        // The others would call again: this must not pass for a plain refusal.
        (Err(e), Err(refused)) => Err(e.context(format!(
            "GitHub refused a call for its rate ({refused:#}) and the pause is not saved, so other kitchn commands may call again"
        ))),
        // An answered call stands: failing it could have it made twice.
        (Err(e), Ok(done)) => {
            crate::human::warn(&format!("GitHub's budget is not noted: {e:#}"));
            Ok(done)
        }
    }
}

/// Whether the shared status may be read as the account `gh` runs as.
///
/// # Errors
/// [`Paused`] when not; otherwise when the budget cannot be read.
pub fn check_status(gh: &Path) -> Result<()> {
    ledger(gh).map_or(Ok(()), |l| l.check(Use::Status, now_secs()))
}

/// Notes `answer`, GitHub's to the shared status query, of which gh said
/// `stderr`.
///
/// # Errors
/// [`Paused`] when it is a refusal; otherwise when it cannot be noted.
pub fn heard(gh: &Path, answer: &Heard<'_>, stderr: &str) -> Result<()> {
    let now = now_secs();
    let refusal = answer.refusal(stderr, now);
    match (ledger(gh), refusal, answer.status) {
        (None, _, _) | (Some(_), None, None) => Ok(()),
        (Some(l), refusal, _) => l.heard(refusal, answer.quota(), now),
    }
}

/// Every account paused at `now`, in name order; an unreadable budget is
/// said as one line of its own.
#[must_use]
pub fn paused(home: &Home, now: u64) -> Vec<String> {
    let Ok(dir) = fs::read_dir(folder(home)) else {
        // No call was ever refused or counted.
        return Vec::new();
    };
    let mut names: Vec<String> = dir
        .filter_map(|e| {
            e.ok()?
                .file_name()
                .to_str()?
                .strip_suffix(".json")
                .map(str::to_owned)
        })
        .collect();
    names.sort_unstable();
    names
        .into_iter()
        .filter_map(|name| {
            let ledger = Ledger::new(home, Account(name));
            match ledger.load() {
                Ok(b) => b
                    .holds(Use::Status, now)
                    .map(|p| ledger.paused(p, now).to_string()),
                Err(e) => Some(format!("{e:#}")),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_797_948_000;

    fn ok<T, E: fmt::Display>(r: std::result::Result<T, E>) -> T {
        r.unwrap_or_else(|e| unreachable!("{e:#}"))
    }

    fn refusal(until: Option<u64>) -> Refusal {
        Refusal {
            until,
            reason: Reason::UsedUp,
        }
    }

    fn until(b: &Budget) -> Option<u64> {
        b.pause.map(|p| p.until)
    }

    fn quota(remaining: u64) -> Quota {
        Quota {
            limit: 5000,
            remaining,
            reset: NOW + 600,
        }
    }

    #[test]
    fn a_refusal_holds_every_call_until_the_time_github_gave() {
        let mut b = Budget::default();
        assert_eq!(b.holds(Use::Command, NOW), None);
        b.refused(refusal(Some(NOW + 900)), NOW);
        for what in [Use::Command, Use::Status] {
            assert_eq!(b.holds(what, NOW + 899).map(|p| p.until), Some(NOW + 900));
            assert_eq!(b.holds(what, NOW + 900), None);
        }
        // An absurd or past time still pauses, within a day.
        let mut far = Budget::default();
        far.refused(refusal(Some(u64::MAX)), NOW);
        assert_eq!(until(&far), Some(NOW + LONGEST));
        let mut past = Budget::default();
        past.refused(refusal(Some(0)), NOW);
        assert_eq!(until(&past), Some(NOW + 1));
    }

    #[test]
    fn without_a_time_the_pause_doubles_up_to_an_hour_and_starts_over_after_an_answer() {
        let mut b = Budget::default();
        let mut now = NOW;
        let mut pauses = Vec::new();
        for _ in 0..8 {
            b.refused(refusal(None), now);
            let end = until(&b).unwrap_or_default();
            pauses.push(end - now);
            now = end;
        }
        assert_eq!(pauses, [60, 120, 240, 480, 960, 1920, 3600, 3600]);
        b.refusals = u32::MAX;
        b.refused(refusal(None), now);
        assert_eq!(until(&b), Some(now + 3600));
        b.answered(None, now + 3600);
        assert_eq!(b, Budget::default());
        b.refused(refusal(None), now);
        assert_eq!(until(&b), Some(now + 60));
    }

    #[test]
    fn a_pause_is_neither_shortened_nor_ended_by_a_call_already_under_way() {
        let mut b = Budget::default();
        b.refused(refusal(Some(NOW + 900)), NOW);
        b.refused(refusal(None), NOW + 1);
        assert_eq!(until(&b), Some(NOW + 900));
        b.answered(Some(quota(4000)), NOW + 2);
        assert_eq!((until(&b), b.refusals), (Some(NOW + 900), 2));
        assert_eq!(b.quota, Some(quota(4000)));
    }

    #[test]
    fn the_tick_leaves_the_last_tenth_to_commands() {
        let with = |remaining| Budget {
            quota: Some(quota(remaining)),
            ..Budget::default()
        };
        assert_eq!(with(500).holds(Use::Status, NOW), None);
        assert_eq!(
            with(499).holds(Use::Status, NOW),
            Some(Pause {
                until: NOW + 600,
                reason: Reason::Low
            })
        );
        assert_eq!(with(499).holds(Use::Command, NOW), None);
        // Whole again.
        assert_eq!(with(499).holds(Use::Status, NOW + 600), None);
    }

    fn answer(status: &str, headers: &str) -> String {
        format!(
            "HTTP/2.0 {status}\nDate: Tue, 22 Dec 2026 13:45:48 GMT\r\n{headers}\r\n{{\"a\": 1}}"
        )
    }

    #[test]
    fn an_answer_is_split_into_status_headers_and_body() {
        let text = answer(
            "200 OK",
            "X-Ratelimit-Limit: 5000\r\nX-Ratelimit-Remaining: 4840\r\nX-Ratelimit-Reset: 77\r\n",
        );
        let h = Heard::read(&text);
        assert_eq!((h.status, h.body), (Some(200), "{\"a\": 1}"));
        assert_eq!(
            h.quota(),
            Some(Quota {
                limit: 5000,
                remaining: 4840,
                reset: 77
            })
        );
        assert_eq!(h.refusal("", NOW), None);
        let bare = Heard::read("{\"a\": 1}");
        assert_eq!((bare.status, bare.body), (None, "{\"a\": 1}"));
        assert_eq!(Heard::read("HTTP/2.0 502 Bad Gateway").body, "");
        assert_eq!(Heard::read("").body, "");
    }

    #[test]
    fn rate_refusals_are_told_from_other_errors() {
        let spent = "X-Ratelimit-Limit: 5000\r\nX-Ratelimit-Remaining: 0\r\nX-Ratelimit-Reset: 1797948900\r\n";
        let left = "X-Ratelimit-Limit: 5000\r\nX-Ratelimit-Remaining: 9\r\nX-Ratelimit-Reset: 1797948900\r\n";
        let of = |status: &str, headers: &str, stderr: &str| {
            Heard::read(&answer(status, headers))
                .refusal(stderr, NOW)
                .map(|r| (r.until, r.reason))
        };
        let used_up = Some((Some(NOW + 900), Reason::UsedUp));
        assert_eq!(
            of("403 Forbidden", spent, "gh: Forbidden (HTTP 403)"),
            used_up
        );
        // GraphQL says it in a 200.
        assert_eq!(
            of(
                "200 OK",
                spent,
                "gh: API rate limit exceeded for user ID 1."
            ),
            used_up
        );
        assert_eq!(
            of("403 Forbidden", "Retry-After: 30\r\n", ""),
            Some((Some(NOW + 30), Reason::TooFast))
        );
        assert_eq!(
            of("503 Unavailable", "Retry-After: 30\r\n", ""),
            Some((Some(NOW + 30), Reason::TooFast))
        );
        assert_eq!(
            of("429 Too Many Requests", left, ""),
            Some((None, Reason::TooFast))
        );
        assert_eq!(
            of(
                "403 Forbidden",
                left,
                "gh: You have exceeded a secondary rate limit (HTTP 403)"
            ),
            Some((None, Reason::TooFast))
        );
        // Not allowed, not found and broken are not about the rate; nor is
        // the last call of the hour, which was answered.
        assert_eq!(
            of(
                "403 Forbidden",
                left,
                "gh: Resource not accessible (HTTP 403)"
            ),
            None
        );
        assert_eq!(of("404 Not Found", left, "gh: Not Found (HTTP 404)"), None);
        assert_eq!(of("502 Bad Gateway", "", "gh: HTTP 502"), None);
        assert_eq!(of("200 OK", spent, ""), None);
    }

    #[test]
    fn a_command_refused_for_its_rate_pauses_the_account_for_the_others() {
        let tmp = ok(tempfile::tempdir());
        let home = Home::new(tmp.path());
        let account = |n: &str| Account::login(n).unwrap_or_else(|| unreachable!("{n}"));
        let ledger = Ledger::new(&home, account("Dana"));
        let fails = |why: &'static str| -> Result<()> {
            guarded_by(Some(&ledger), || Err(anyhow::anyhow!(why)))
        };
        // Another error changes nothing.
        assert!(fails("gh pr: HTTP 404: Not Found").is_err());
        assert_eq!(ok(ledger.load()), Budget::default());
        // The refusal is the command's own error; then no call is made.
        let e = fails("gh pr: HTTP 403: API rate limit exceeded")
            .map_or_else(|e| e, |()| unreachable!());
        assert!(e.to_string().contains("API rate limit exceeded"));
        let e = guarded_by(Some(&ledger), || -> Result<()> {
            unreachable!("a call was made")
        })
        .map_or_else(|e| e, |()| unreachable!());
        assert!(e.is::<Paused>());
        assert_eq!(
            e.to_string(),
            "GitHub calls as dana are paused for 1 min: its rate limit is used up"
        );
        // Another account goes on, and the board names the paused one.
        let other = Ledger::new(&home, account("ana"));
        assert_eq!(ok(guarded_by(Some(&other), || Ok(7))), 7);
        assert_eq!(paused(&home, now_secs()), [e.to_string()]);
        assert!(paused(&home, now_secs() + 3600).is_empty());
    }

    #[test]
    fn a_refusal_that_cannot_be_saved_is_the_calls_error() {
        let tmp = ok(tempfile::tempdir());
        let ledger = Ledger::new(&Home::new(tmp.path()), Account("dana".into()));
        // A folder where the new budget would be written.
        ok(fs::create_dir_all(ledger.path.with_extension("json.tmp")));
        let refused = guarded_by(Some(&ledger), || -> Result<()> {
            Err(anyhow::anyhow!("HTTP 403: API rate limit exceeded"))
        });
        let e = refused.map_or_else(|e| format!("{e:#}"), |()| String::new());
        assert!(e.contains("API rate limit exceeded"), "{e}");
        assert!(e.contains("the pause is not saved"), "{e}");
        assert!(e.contains("dana.json.tmp"), "{e}");
        // The shared status read fails with it too.
        let status = ledger.heard(Some(refusal(None)), None, NOW);
        assert!(status.is_err_and(|e| !e.is::<Paused>()));
        // Another failure is only itself.
        let other = guarded_by(Some(&ledger), || -> Result<()> {
            Err(anyhow::anyhow!("HTTP 404"))
        });
        assert!(other.is_err_and(|e| e.to_string() == "HTTP 404"));
    }

    #[test]
    fn a_house_without_budgets_or_with_a_broken_one_still_calls() {
        let tmp = ok(tempfile::tempdir());
        let home = Home::new(tmp.path());
        assert!(paused(&home, NOW).is_empty());
        let ledger = Ledger::new(&home, Account("dana".into()));
        ok(kitchn_core::private::create_dir_all(folder(&home)));
        ok(fs::write(&ledger.path, "{half"));
        assert_eq!(ok(guarded_by(Some(&ledger), || Ok(7))), 7);
    }

    #[test]
    fn a_wrapper_names_its_account() {
        let home = Home::new("/kr");
        let of = |gh: &str| Account::of(&home, Path::new(gh)).0;
        assert_eq!(of("/kr/gh/Dana-Work/gh"), "dana-work");
        assert_eq!(Account::login("not a login"), None);
        assert_eq!(Account::login("../x"), None);
        assert_eq!(Account(UNKNOWN.into()).to_string(), "gh's active account");
    }
}
