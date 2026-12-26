//! `kitchn comment`, and the sous-chef's `kitchn issue new`: text that goes
//! out on GitHub once the owner approved every word of it.
//!
//! What is posted carries a hidden marker, the approval's random id, so that
//! one whose answer was lost is found again.

use std::path::PathBuf;

use anyhow::{Result, bail};
use kitchn_core::Home;
use serde_json::{Value, json};

use super::api::{self, Api};
use super::{Operation, Outward, Ran, Sent, outgoing, pr, read, shown};
use crate::adopt::one_line;
use crate::approval::exact::{Approval, Effect};
use crate::issue::BodySource;
use crate::repo::Repo;

/// What the question says of the marker ([`marker`]).
const HIDDEN: &str =
    "kitchn adds a hidden line with a random id, so that it can find the post again.";

/// The most items GitHub lists on a page.
const PAGE: usize = 100;

/// The most pages of labels that are read.
const LABEL_PAGES: usize = 20;

/// The options of `kitchn comment`.
#[derive(Debug, clap::Args)]
pub struct CommentArgs {
    /// The issue's or pull request's number.
    pub number: u64,
    /// The comment, from a file, or "-" for standard input.
    #[arg(long)]
    pub body_file: PathBuf,
    /// A folder inside the repository.
    #[arg(short = 'C', default_value = ".")]
    pub dir: PathBuf,
    /// Ask the owner, on the board, to approve it instead.
    #[arg(long)]
    pub ask: bool,
}

/// `kitchn comment`.
///
/// # Errors
/// When the caller may not, GitHub has no such number, the owner did not
/// approve exactly this, or it was refused or not confirmed.
pub fn comment(args: CommentArgs) -> Result<()> {
    let home = Home::from_env()?;
    let body = BodySource::from_cli(Some(args.body_file)).read(std::io::stdin().lock())?;
    let body = outgoing(&body, "the comment")?;
    if body.trim().is_empty() {
        bail!("the comment is empty");
    }
    let repo = Repo::resolve(&args.dir)?;
    let out = Outward::open(&home, &repo.project, &repo.slug, Operation::Comment)?;
    let number = args.number;
    let on = out
        .api
        .get(&format!("repos/{}/issues/{number}", out.slug), &[])?;
    let what = if on.get("pull_request").is_some() {
        "pull request"
    } else {
        "issue"
    };
    let title = on.get("title").and_then(Value::as_str).unwrap_or_default();
    let text = format!(
        "Comment on {what} #{number} in {} as {}?\n\nIts title, by others: {}\n\nThe comment:\n\n{body}\n\nExactly this goes out, once. {HIDDEN}",
        out.slug,
        out.account,
        one_line(&shown(title)),
    );
    let change = out.of_sous(Effect::Comment { number, body })?;
    println!("{}", out.run(change, &text, args.ask)?.said());
    Ok(())
}

/// The sous-chef's `kitchn issue new` in `repo`: with `ask` it asks the
/// owner, else it creates the issue they approved and prints its number and
/// page, separated by a tab.
///
/// # Errors
/// When the caller may not, a label is not there, the owner did not approve
/// exactly this, or it was refused or not confirmed.
pub fn issue(
    home: &Home,
    repo: &Repo,
    (title, body): (&str, &str),
    labels: &[String],
    ask: bool,
) -> Result<()> {
    let title = pr::one_title(title)?;
    let body = outgoing(body, "the issue's text")?;
    let out = Outward::open(home, &repo.project, &repo.slug, Operation::NewIssue)?;
    known_labels(&out, labels)?;
    let text = format!(
        "Create this issue in {} as {}?\n\nTitle: {title}\nLabels: {}\n\n{}\n\nExactly this goes out, once. {HIDDEN}",
        out.slug,
        out.account,
        if labels.is_empty() {
            "none".to_owned()
        } else {
            labels.join(", ")
        },
        if body.is_empty() {
            "(no text)"
        } else {
            body.as_str()
        },
    );
    let change = out.of_sous(Effect::CreateIssue {
        title,
        body,
        labels: labels.to_vec(),
    })?;
    match out.run(change, &text, ask)? {
        Ran::Asked(said) => println!("{}", said.trim_end()),
        Ran::There { said, page } => {
            let number = page.rsplit('/').next().unwrap_or_default();
            println!("{number}\t{page}");
            crate::util::say(&said);
        }
    }
    Ok(())
}

/// Refuses a label GitHub does not have: posting it would create it.
fn known_labels(out: &Outward<'_>, labels: &[String]) -> Result<()> {
    if labels.is_empty() {
        return Ok(());
    }
    let mut known = Vec::new();
    for page in 1..=LABEL_PAGES {
        let found = list(&out.api, &format!("repos/{}/labels", out.slug), page, &[])?;
        let last = found.len() < PAGE;
        known.extend(
            found
                .iter()
                .filter_map(|l| l.get("name")?.as_str().map(str::to_lowercase)),
        );
        if last {
            break;
        }
    }
    match labels.iter().find(|l| !known.contains(&l.to_lowercase())) {
        None => Ok(()),
        Some(label) => bail!(
            "{} has no label {label:?}: create it there first, or leave it out; nothing was sent",
            out.slug
        ),
    }
}

/// Page `page` of the list at `endpoint`.
pub(super) fn list(
    api: &Api,
    endpoint: &str,
    page: usize,
    fields: &[(&str, &str)],
) -> Result<Vec<Value>> {
    let (size, page) = (PAGE.to_string(), page.to_string());
    let mut all = vec![("per_page", size.as_str()), ("page", page.as_str())];
    all.extend(fields);
    match api.get(endpoint, &all)? {
        Value::Array(items) => Ok(items),
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) | Value::Object(_) => {
            bail!("GitHub's answer to {endpoint} is no list")
        }
    }
}

/// The hidden line that goes out with the text of `a`: anyone may read it,
/// so it says nothing of the project.
fn marker(a: &Approval) -> String {
    format!("<!-- kitchn-write {} -->", a.mark)
}

/// `body` with the marker of `a`.
fn marked(a: &Approval, body: &str) -> String {
    let mark = marker(a);
    if body.is_empty() {
        mark
    } else {
        format!("{body}\n\n{mark}")
    }
}

/// The page of what the account posted with the marker of `a`, among
/// `posted`.
fn carrying(posted: &[Value], a: &Approval) -> Option<String> {
    let mark = marker(a);
    posted
        .iter()
        .find(|p| {
            let body = p.get("body").and_then(Value::as_str).unwrap_or_default();
            let by = p
                .pointer("/user/login")
                .and_then(Value::as_str)
                .unwrap_or_default();
            body.contains(&mark) && by.eq_ignore_ascii_case(&a.change.account)
        })
        .and_then(api::page)
}

/// Where the comment of `a` on `number` is, among the newest there.
pub(super) fn find_comment(out: &Outward<'_>, a: &Approval, number: u64) -> Result<Option<String>> {
    let (posted, _) = read::newest_comments(&out.api, &out.slug, number)?;
    Ok(carrying(&posted, a))
}

/// Where the issue of `a` is, among the account's newest.
pub(super) fn find_issue(out: &Outward<'_>, a: &Approval) -> Result<Option<String>> {
    let fields = [
        ("state", "all"),
        ("creator", a.change.account.as_str()),
        ("sort", "created"),
        ("direction", "desc"),
    ];
    let posted = list(&out.api, &format!("repos/{}/issues", out.slug), 1, &fields)?;
    Ok(carrying(&posted, a))
}

/// Posts the comment `body` of `a` on `number`.
pub(super) fn send_comment(out: &Outward<'_>, a: &Approval, number: u64, body: &str) -> Sent {
    out.api.post(
        &format!("repos/{}/issues/{number}/comments", out.slug),
        &json!({"body": marked(a, body)}),
    )
}

/// Creates the issue of `a`.
pub(super) fn send_issue(
    out: &Outward<'_>,
    a: &Approval,
    (title, body): (&str, &str),
    labels: &[String],
) -> Sent {
    out.api.post(
        &format!("repos/{}/issues", out.slug),
        &json!({"title": title, "body": marked(a, body), "labels": labels}),
    )
}

#[cfg(test)]
mod tests {
    use kitchn_core::TaskId;

    use super::*;
    use crate::approval::exact::Stage;

    fn posted(mark: &str) -> Approval {
        Approval {
            question: 3,
            mark: mark.into(),
            text: String::new(),
            asked_at: String::new(),
            change: crate::approval::exact::Change {
                house: "/kr".into(),
                project: "shop".into(),
                account: "shop-bot".into(),
                repo: "acme/shop".into(),
                task: TaskId::new("shop-sous").unwrap_or_else(|e| unreachable!("{e}")),
                run: String::new(),
                effect: Effect::Comment {
                    number: 7,
                    body: "Done.".into(),
                },
            },
            approved: None,
            stage: Stage::Asked,
        }
    }

    #[test]
    fn a_lost_post_is_known_by_its_own_marker_from_its_own_account() {
        let a = posted("1f0c");
        let of =
            |body: &str, by: &str| json!({"body": body, "user": {"login": by}, "html_url": "page"});
        let body = marked(&a, "Done.");
        assert_eq!(body, "Done.\n\n<!-- kitchn-write 1f0c -->");
        let found = |p: Value| carrying(&[of("hello", "shop-bot"), p], &a);
        assert_eq!(found(of(&body, "Shop-Bot")).as_deref(), Some("page"));
        assert_eq!(found(of("Done.", "shop-bot")), None);
        assert_eq!(
            found(of(&marked(&posted("1f0c7"), "Done."), "shop-bot")),
            None
        );
        assert_eq!(found(of(&body, "stranger")), None, "a stranger copied it");
        assert_eq!(marked(&a, ""), "<!-- kitchn-write 1f0c -->");
    }
}
