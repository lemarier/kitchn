//! `kitchn pr open`: a pull request for a cook's branch.
//!
//! One approval covers the push the pull request needs and its text, so the
//! owner answers one question. The new pull request is attached to the cook.

use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use kitchn_core::{AskAction, Home};
use serde_json::{Value, json};

use super::push::{self, Going};
use super::{Operation, Outward, Ran, Sent, api, outgoing};
use crate::approval::exact::{BranchMove, Change, Effect};
use crate::issue::BodySource;
use crate::land;

/// How long git may take to say where the target branch is.
const LIMIT: Duration = Duration::from_secs(120);

/// The options of `kitchn pr open`.
#[derive(Debug, clap::Args)]
pub struct OpenArgs {
    /// The cook.
    pub task: String,
    /// The title.
    #[arg(long)]
    pub title: String,
    /// The text, from a file, or "-" for standard input.
    #[arg(long)]
    pub body_file: Option<std::path::PathBuf>,
    /// The branch it goes into (default: the one the cook started from).
    #[arg(long)]
    pub base: Option<String>,
    /// Open it as a draft.
    #[arg(long)]
    pub draft: bool,
    /// Ask the owner, on the board, to approve it instead.
    #[arg(long)]
    pub ask: bool,
}

/// `kitchn pr open`.
///
/// # Errors
/// When the caller may not, the branch cannot be pushed as it is, the owner
/// did not approve exactly this, or it was refused or not confirmed.
pub fn open(args: OpenArgs) -> Result<()> {
    let home = Home::from_env()?;
    let title = one_title(&args.title)?;
    let body = outgoing(
        &BodySource::from_cli(args.body_file).read(std::io::stdin().lock())?,
        "the pull request's text",
    )?;
    let cook = push::cook(&home, &args.task)?;
    let project = crate::workspace::project_of(&home, &cook.root);
    let out = Outward::open(&home, &project, &cook.repo, Operation::OpenPr)?;
    let going = Going::read(&out, &cook, AskAction::Pr)?;
    going.not_ahead()?;
    let base = args
        .base
        .or_else(|| land::default_onto(&cook))
        .context("the task names no branch it started from: pass --base")?;
    let (wt, _) = land::checkout_of(&cook)?;
    on_github(&out, &wt, &base)?;
    let text = format!(
        "Open {} in {} as {}, {} into {base}?\n\nTitle: {title}\n\n{}\n\n{}\n\nExactly this goes out, once{}.",
        if args.draft {
            "a draft pull request"
        } else {
            "a pull request"
        },
        out.slug,
        out.account,
        going.to.branch,
        if body.is_empty() {
            "(no text)"
        } else {
            body.as_str()
        },
        going.shown(),
        if going.pushes() {
            ", with the push of its branch"
        } else {
            ""
        },
    );
    let effect = Effect::OpenPr {
        to: going.to,
        base,
        title,
        body,
        draft: args.draft,
    };
    let change = Change::of_cook(&home, &cook, (&project, &out.account), effect);
    let ran = out.run(change, &text, args.ask)?;
    println!("{}", ran.said());
    if let Ran::There { page, .. } = &ran
        && let Some(number) = number(page)
        && cook.pr != Some(number)
    {
        crate::ci::attach_in(&home, &cook.id, number)
            .with_context(|| format!("{page} is open, but {} does not name it", cook.id))?;
    }
    Ok(())
}

/// `title` as a pull request's or an issue's: one line, nothing in it that
/// must not go out.
pub(super) fn one_title(title: &str) -> Result<String> {
    let title = outgoing(title.trim(), "the title")?;
    if title.is_empty() {
        bail!("the title is empty");
    }
    if title.contains(['\n', '\t']) {
        bail!("the title must be one line");
    }
    Ok(title)
}

/// Refuses a target branch GitHub does not have.
fn on_github(out: &Outward<'_>, wt: &Path, base: &str) -> Result<()> {
    let until = Instant::now() + LIMIT;
    let way = push::Way::new(wt.to_owned(), out.git_env()?, &out.slug)?;
    if way.head(until, base)?.is_none() {
        bail!(
            "{} has no branch {base}: push it first, or pass --base; nothing was sent",
            out.slug
        );
    }
    Ok(())
}

/// The number in a pull request's page.
fn number(page: &str) -> Option<u64> {
    page.rsplit_once("/pull/")?.1.parse().ok()
}

/// The open pull request of a branch into its target, against the one asked
/// for.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Open {
    /// There is none.
    None,
    /// It is the one asked for: its page.
    This(String),
    /// It is another one.
    Other {
        /// Its page.
        page: String,
        /// What it has otherwise.
        what: Differs,
    },
}

/// What an open pull request has otherwise than the one asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Differs {
    Base,
    Title,
    Text,
    Draft,
    /// Its head alone.
    Head,
}

impl std::fmt::Display for Differs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Base => "another target branch",
            Self::Title => "another title",
            Self::Text => "another text",
            Self::Draft => "another draft state",
            Self::Head => "another head",
        })
    }
}

/// The open pull request of the branch `to` names into the target of
/// `request`: GitHub lets there be one.
///
/// # Errors
/// When GitHub does not say.
pub(super) fn open_one(out: &Outward<'_>, to: &BranchMove, request: &Value) -> Result<Open> {
    let (owner, _) = out.slug.split_once('/').context("odd repository name")?;
    let base = request
        .get("base")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let found = out.api.get(
        &format!("repos/{}/pulls", out.slug),
        &[
            ("state", "open"),
            ("head", &format!("{owner}:{}", to.branch)),
            ("base", base),
        ],
    )?;
    let found = found
        .as_array()
        .context("GitHub's list of pull requests does not read")?;
    let Some(p) = found.first() else {
        return Ok(Open::None);
    };
    let page = api::page(p).context("GitHub's pull request names no page")?;
    Ok(match differs(p, to, request) {
        None => Open::This(page),
        Some(what) => Open::Other { page, what },
    })
}

/// The page of the pull request asked for, if it is open.
///
/// # Errors
/// When GitHub does not say, or another one is open in its place.
pub(super) fn already(
    out: &Outward<'_>,
    change: &Change,
    to: &BranchMove,
    request: &Value,
) -> Result<Option<String>> {
    match open_one(out, to, request)? {
        Open::None => Ok(None),
        Open::This(page) => Ok(Some(page)),
        Open::Other { page, what } => {
            let next = match what {
                Differs::Head => format!("kitchn push {} updates it", change.task),
                Differs::Base | Differs::Title | Differs::Text | Differs::Draft => {
                    "change or close that one on GitHub first".to_owned()
                }
            };
            bail!(
                "{} has a pull request open already, {page}, with {what} than asked for: {next}; nothing was sent",
                to.branch
            )
        }
    }
}

/// What the pull request `p` has otherwise than `request` at the head of
/// `to`; `None` when it is that one. Its head comes last: a push mends that.
fn differs(p: &Value, to: &BranchMove, request: &Value) -> Option<Differs> {
    let text = |v: &Value, at: &str| {
        let text = v.pointer(at).and_then(Value::as_str).unwrap_or_default();
        text.replace("\r\n", "\n").trim_end().to_owned()
    };
    let draft = |v: &Value| v.get("draft").and_then(Value::as_bool);
    if text(p, "/base/ref") != text(request, "/base") {
        Some(Differs::Base)
    } else if text(p, "/title") != text(request, "/title") {
        Some(Differs::Title)
    } else if text(p, "/body") != text(request, "/body") {
        Some(Differs::Text)
    } else if draft(p) != draft(request) {
        Some(Differs::Draft)
    } else if text(p, "/head/sha") != to.head {
        Some(Differs::Head)
    } else {
        None
    }
}

/// Pushes the approved head where it is not there yet, then opens the pull
/// request `change` describes.
pub(super) fn send(out: &Outward<'_>, change: &Change, to: &BranchMove, request: &Value) -> Sent {
    let pushes = to.from.as_deref() != Some(to.head.as_str());
    if pushes {
        match push::send(out, change, to) {
            Sent::Done(_) => {}
            not @ (Sent::Refused(_) | Sent::Unknown(_)) => return not,
        }
    }
    let note = if pushes {
        " (its branch was pushed)"
    } else {
        ""
    };
    // A pull request holds whatever its branch is at: only what was approved.
    if let Err(e) = push::at_head(out, change, to) {
        return Sent::Refused(format!("{e:#}{note}"));
    }
    match out.api.post(&format!("repos/{}/pulls", out.slug), request) {
        Sent::Refused(why) => Sent::Refused(format!("{why}{note}")),
        sent @ (Sent::Done(_) | Sent::Unknown(_)) => sent,
    }
}

/// What GitHub is asked to open.
pub(super) fn request(to: &BranchMove, base: &str, title: &str, body: &str, draft: bool) -> Value {
    json!({"title": title, "body": body, "head": to.branch, "base": base, "draft": draft})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_title_is_one_line_with_nothing_hidden_in_it() {
        assert_eq!(
            one_title(" feat: show euros ").ok().as_deref(),
            Some("feat: show euros")
        );
        for bad in ["", "  ", "feat: a\nb", "feat: a\tb", "feat: \u{1b}[31mred"] {
            assert!(one_title(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_page_gives_its_pull_requests_number() {
        assert_eq!(number("https://github.com/acme/shop/pull/12"), Some(12));
        assert_eq!(number("https://github.com/acme/shop/issues/12"), None);
        assert_eq!(number("https://github.com/acme/shop/pull/12#x"), None);
    }

    #[test]
    fn only_the_very_pull_request_asked_for_is_taken_for_it() {
        let to = BranchMove {
            branch: "dana/euro".into(),
            from: None,
            head: "a".repeat(40),
            tree: "b".repeat(40),
        };
        let asked = request(&to, "main", "feat: euros", "Why\n\nMore", false);
        let open = |at: &str, to: Value| {
            let mut p = json!({"title": "feat: euros", "body": "Why\r\n\r\nMore\r\n", "draft": false,
                "base": {"ref": "main"}, "head": {"sha": "a".repeat(40)}});
            if let Some(v) = p.pointer_mut(at) {
                *v = to;
            }
            p
        };
        assert_eq!(differs(&open("/none", json!(0)), &to, &asked), None);
        for (at, now, what) in [
            ("/base/ref", json!("next"), Differs::Base),
            ("/head/sha", json!("c"), Differs::Head),
            ("/title", json!("feat: yen"), Differs::Title),
            ("/body", json!(null), Differs::Text),
            ("/draft", json!(true), Differs::Draft),
        ] {
            assert_eq!(differs(&open(at, now), &to, &asked), Some(what));
        }
    }
}
