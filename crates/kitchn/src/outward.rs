//! kitchn's own writes to a code host, each approved by the owner exactly
//! ([`crate::approval::exact`]) and made as the project's account.
//!
//! A write goes through [`Outward::run`]: the ones whose outcome was lost are
//! looked up on the code host first, one already there is not made again,
//! then the owner is asked, or the approval is used and the write made. What
//! the code host does not confirm is recorded as unknown, never as failed.
//!
//! The account is the one the project's settings name, whatever the caller's
//! environment holds. Only GitHub has named accounts: on another code host
//! every operation here is refused by name. What is read goes through the same
//! account ([`read`]) and needs no approval.

mod api;
pub mod post;
pub mod pr;
pub mod push;
pub mod read;

use std::fmt;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use kitchn_core::Home;

use self::api::Api;
use crate::account::Gh;
use crate::approval::exact::{Approval, Approvals, Change, Effect, Stage};
use crate::caller::Seat;
use crate::code_host::CodeHost;
use crate::util::now_utc;

/// What is done on a code host, as the command that does it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operation {
    /// Pushes a branch.
    Push,
    /// Opens a pull request.
    OpenPr,
    /// Comments on an issue or a pull request.
    Comment,
    /// Creates an issue for an agent.
    NewIssue,
    /// Reads an issue.
    ViewIssue,
    /// Reads a pull request.
    ViewPr,
}

impl fmt::Display for Operation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Push => "kitchn push",
            Self::OpenPr => "kitchn pr open",
            Self::Comment => "kitchn comment",
            Self::NewIssue => "kitchn issue new from an agent",
            Self::ViewIssue => "kitchn issue view",
            Self::ViewPr => "kitchn pr view",
        })
    }
}

/// The repository `host` is on GitHub, for `op`.
///
/// # Errors
/// Naming `op`, on any other code host or none.
pub fn on_github(host: &CodeHost, op: Operation) -> Result<&str> {
    match host {
        CodeHost::GitHub { slug, .. } => Ok(slug),
        CodeHost::GitLab { .. } | CodeHost::Azure(_) => bail!(
            "{op} is not supported on {}: kitchn keeps named accounts for GitHub only, and uses no other login; nothing was sent",
            host.describe()
        ),
        CodeHost::Local { .. } => bail!(
            "{op} needs a code host, and {}; nothing was sent",
            host.describe()
        ),
    }
}

/// Refuses `op` for `project` from anyone but the owner and that project's
/// sous-chef: `seat` is where the caller runs.
fn lead(seat: &Seat, project: &str, op: Operation) -> Result<()> {
    match seat {
        Seat::Owner => Ok(()),
        Seat::Board(p) | Seat::Sous(p) if p == project => Ok(()),
        Seat::Board(p) | Seat::Sous(p) => {
            bail!("{op} for {project} is not {p}'s sous-chef's to run; nothing was sent")
        }
        Seat::Worker(task) => bail!(
            "{op} is the owner's and the sous-chef's, and {task} is a worker: put it in your report; nothing was sent"
        ),
    }
}

/// What came of a write.
#[derive(Debug, PartialEq, Eq)]
enum Sent {
    /// It is there: its page, or where.
    Done(String),
    /// It was not made.
    Refused(String),
    /// It may have been.
    Unknown(String),
}

/// What [`Outward::run`] did.
#[derive(Debug)]
enum Ran {
    /// The owner was asked: what to print.
    Asked(String),
    /// It is on the code host.
    There {
        /// What to print.
        said: String,
        /// Its page.
        page: String,
    },
}

impl Ran {
    /// What to print.
    fn said(&self) -> &str {
        match self {
            Self::Asked(said) | Self::There { said, .. } => said.trim_end(),
        }
    }
}

/// `text` as it goes out, `what` it is: line ends as `\n`, no blank end.
///
/// # Errors
/// When it holds control or invisible characters, which the owner would not
/// see on the board, or what looks like a secret.
fn outgoing(text: &str, what: &str) -> Result<String> {
    let text = text.replace("\r\n", "\n").trim_end().to_owned();
    if shown(&text) != text {
        bail!("{what} holds control or invisible characters: leave them out; nothing was sent");
    }
    if kitchn_core::redact(&text) != text {
        bail!("{what} holds what looks like a secret: leave it out; nothing was sent");
    }
    Ok(text)
}

/// `text` without control characters, and without the invisible ones that
/// reorder or hide text.
fn shown(text: &str) -> String {
    crate::adopt::printable(text)
        .chars()
        .filter(|c| {
            !matches!(c,
                '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}'
                | '\u{2060}'..='\u{2069}' | '\u{feff}' | '\u{e0000}'..='\u{e007f}')
        })
        .collect()
}

/// A project's way out: its repository and account, checked.
#[derive(Debug)]
pub struct Outward<'a> {
    home: &'a Home,
    project: String,
    gh: Gh,
    api: Api,
    slug: String,
    account: String,
}

impl<'a> Outward<'a> {
    /// `project`'s way out to `repo` for `op`: refused unless the caller may
    /// run it, the repository is on GitHub, and GitHub says the login of the
    /// project's account is its own.
    fn open(home: &'a Home, project: &str, repo: &str, op: Operation) -> Result<Self> {
        let seat = crate::caller::my_seat(home, &kitchn_core::RexCli::from_env())?;
        lead(&seat, project, op)?;
        let gh = crate::account::gh_for(home, project)?;
        let host = CodeHost::from_repo(repo, gh.clone());
        let slug = on_github(&host, op)?.to_owned();
        host.check_write()?;
        let account = gh
            .login()
            .context("the project names no account: nothing was sent")?
            .to_owned();
        Ok(Self {
            home,
            project: project.to_owned(),
            api: Api::new(gh.clone()),
            gh,
            slug,
            account,
        })
    }

    /// The folder and git environment for the branch of `change`'s task.
    fn checkout(&self, change: &Change) -> Result<(PathBuf, Vec<(String, String)>)> {
        let cook = self.home.load(&change.task)?;
        let (wt, _) = crate::land::checkout_of(&cook)?;
        Ok((wt, self.git_env()?))
    }

    /// git's settings to reach GitHub as the account.
    fn git_env(&self) -> Result<Vec<(String, String)>> {
        crate::land::push_env(&self.gh, &self.slug, true)
    }

    /// Asks the owner for `change` with `ask`, in the words `text` gives,
    /// else makes it once they approved it; what to print. One the code host
    /// has already is not made again.
    ///
    /// # Errors
    /// When it is not approved, the code host refuses it or does not confirm
    /// it, or a record cannot be read or written.
    fn run(&self, change: Change, text: &str, ask: bool) -> Result<Ran> {
        let writes = Approvals::of(self.home, &self.project)?;
        let _held = writes.hold()?;
        for a in writes.unsettled(&change)? {
            let n = a.question;
            let same = a.change.effect.same_write(&change.effect);
            let found = match self.find(&a) {
                Ok(found) => found,
                // Another write, still unknown: it does not hold this one up.
                Err(_) if !same => continue,
                Err(e) => {
                    return Err(e.context(format!(
                        "the write Q{n} approved may have been made, and kitchn cannot tell; nothing was sent again"
                    )));
                }
            };
            let at = now_utc();
            if let Some(page) = found {
                let said = format!("{} is there already: {page}", a.change.effect.named());
                let done = Stage::Done {
                    at,
                    page: page.clone(),
                };
                writes.end(a, done)?;
                if same {
                    return Ok(Ran::There { said, page });
                }
            } else {
                writes.end(a, Stage::Lost { at })?;
            }
        }
        if let Some(page) = self.already(&change)? {
            let said = format!(
                "{} is there already: {page}; nothing was sent",
                change.effect.named()
            );
            return Ok(Ran::There { said, page });
        }
        if ask {
            let earlier = writes.lost(&change)?.map_or_else(String::new, |n| {
                format!("An earlier try (Q{n}) got no answer, and GitHub shows no trace of it.\n\n")
            });
            let q = writes.ask(change, &format!("{earlier}{text}"))?;
            return Ok(Ran::Asked(crate::ask::asked_line(&format!(
                "{} as Q{q}, on the board's Questions tab; once approved, the same command without --ask does it",
                crate::ask::owner(self.home)
            ))));
        }
        let a = writes.claim(&change)?;
        self.finish(&writes, a)
    }

    /// Makes the write of the claimed `a` and records what came of it.
    fn finish(&self, writes: &Approvals<'_>, a: Approval) -> Result<Ran> {
        let sent = self.send(&a);
        let (n, what, at) = (a.question, a.change.effect.named(), now_utc());
        let unrecorded = || format!("Q{n}'s record does not say what came of it");
        match sent {
            Sent::Done(page) => {
                let said = format!("{what}, as {}: {page}", self.account);
                let done = Stage::Done {
                    at,
                    page: page.clone(),
                };
                // It is made, whatever becomes of its record.
                if let Err(e) = writes.end(a, done).with_context(unrecorded) {
                    crate::human::warn(&format!("{said}, but {e:#}"));
                }
                Ok(Ran::There { said, page })
            }
            Sent::Refused(why) => {
                let said = format!("{what} did not go out: {why}; the approval in Q{n} is used up");
                writes
                    .end(a, Stage::Refused { at, why })
                    .with_context(unrecorded)?;
                bail!("{said}")
            }
            Sent::Unknown(why) => {
                let said = format!(
                    "unknown whether {what} went out: {why}. Nothing is sent again: the same command looks on GitHub first"
                );
                writes
                    .end(a, Stage::Unknown { at, why })
                    .with_context(unrecorded)?;
                bail!("{said}")
            }
        }
    }

    /// The change `effect` of the project's sous-chef's.
    fn of_sous(&self, effect: Effect) -> Result<Change> {
        Ok(Change {
            house: crate::approval::house_of(self.home),
            project: self.project.clone(),
            account: self.account.clone(),
            repo: self.slug.clone(),
            task: crate::sous::task_id(&self.project)?,
            run: String::new(),
            effect,
        })
    }

    /// Where the write of `a`, begun earlier, is; `None` when the code host
    /// does not have it.
    fn find(&self, a: &Approval) -> Result<Option<String>> {
        match &a.change.effect {
            Effect::Push { to } => push::served(self, &a.change, to),
            Effect::OpenPr {
                to,
                base,
                title,
                body,
                draft,
            } => match pr::open_one(self, to, &pr::request(to, base, title, body, *draft))? {
                pr::Open::This(page) => Ok(Some(page)),
                // GitHub has room for one: with another in its place, this
                // one is not there, and its record ends.
                pr::Open::None | pr::Open::Other { .. } => Ok(None),
            },
            Effect::Comment { number, .. } => post::find_comment(self, a, *number),
            Effect::CreateIssue { .. } => post::find_issue(self, a),
        }
    }

    /// Where what `change` would make is already, if it is. The same text
    /// may be meant twice: its approval says whether it is.
    fn already(&self, change: &Change) -> Result<Option<String>> {
        match &change.effect {
            Effect::Push { to } => push::served(self, change, to),
            Effect::OpenPr {
                to,
                base,
                title,
                body,
                draft,
            } => {
                let request = pr::request(to, base, title, body, *draft);
                pr::already(self, change, to, &request)
            }
            Effect::Comment { .. } | Effect::CreateIssue { .. } => Ok(None),
        }
    }

    /// Makes the write of `a`.
    fn send(&self, a: &Approval) -> Sent {
        match &a.change.effect {
            Effect::Push { to } => push::send(self, &a.change, to),
            Effect::OpenPr {
                to,
                base,
                title,
                body,
                draft,
            } => {
                let request = pr::request(to, base, title, body, *draft);
                pr::send(self, &a.change, to, &request)
            }
            Effect::Comment { number, body } => post::send_comment(self, a, *number, body),
            Effect::CreateIssue {
                title,
                body,
                labels,
            } => post::send_issue(self, a, (title, body), labels),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OPERATIONS: &[Operation] = &[
        Operation::Push,
        Operation::OpenPr,
        Operation::Comment,
        Operation::NewIssue,
        Operation::ViewIssue,
        Operation::ViewPr,
    ];

    #[test]
    fn a_code_host_without_named_accounts_refuses_each_operation_by_name() {
        for (repo, host) in [
            ("gitlab.example.com/acme/shop", "GitLab"),
            ("dev.azure.com/acme/web/shop", "Azure DevOps"),
            ("local/shop", "no issues"),
        ] {
            let host_of = CodeHost::from_repo(repo, Gh::nobody());
            for &op in OPERATIONS {
                let said = on_github(&host_of, op).map_err(|e| e.to_string());
                let said = said.err().unwrap_or_default();
                assert!(said.starts_with(&op.to_string()), "{said}");
                assert!(
                    said.contains(host) && said.contains("nothing was sent"),
                    "{said}"
                );
            }
        }
        let github = CodeHost::from_repo("acme/shop", Gh::nobody());
        assert_eq!(on_github(&github, Operation::Push).ok(), Some("acme/shop"));
    }

    #[test]
    fn text_goes_out_only_as_the_owner_sees_it() {
        let ok = |t: &str| outgoing(t, "the text").ok();
        assert_eq!(
            ok("Why\r\n\n- `a` \u{1f35e}\tb\n\n").as_deref(),
            Some("Why\n\n- `a` \u{1f35e}\tb")
        );
        assert_eq!(ok("").as_deref(), Some(""));
        for hidden in [
            "a\u{1b}[2Jb",
            "a\u{202e}b",
            "a\u{200b}b",
            "a\u{e0041}b",
            "a\rb",
        ] {
            assert_eq!(ok(hidden), None, "{hidden:?}");
        }
        let token = format!("ghp_{}", "a1B2".repeat(9));
        assert_eq!(ok(&format!("use {token}")), None);
    }

    #[test]
    fn only_the_owner_and_the_projects_own_sous_chef_write() {
        let may = |seat: Seat| lead(&seat, "shop", Operation::Push).is_ok();
        assert!(may(Seat::Owner));
        assert!(may(Seat::Sous("shop".into())));
        assert!(may(Seat::Board("shop".into())));
        assert!(!may(Seat::Sous("bakery".into())));
        assert!(!may(Seat::Board("bakery".into())));
        assert!(!may(Seat::Worker("shop-i7".into())));
    }
}
