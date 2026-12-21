//! Stacked pull requests: one whose base is another open one's branch is
//! reviewed against that one's head, and a queue reviews a stack from the
//! bottom up.

use anyhow::{Context, Result};
use serde::Deserialize;

use crate::change_head::{ChangeHead, CommitSha};
use crate::code_host::CodeHost;

/// The open pull or merge request a change is stacked on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Parent {
    /// Its number.
    pub number: u64,
    /// The commit it is at.
    pub head: CommitSha,
    /// Its branch: the change's base.
    pub head_branch: String,
}

/// Where a change sits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Lineage {
    /// Its base is no open change's branch: reviewed against its target.
    Root,
    /// Its base is this open change's branch.
    Stacked(Parent),
    /// The code host cannot say: why.
    Unknown(&'static str),
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GitHubOpen {
    number: u64,
    head_ref_name: String,
    head_ref_oid: String,
}

#[derive(Deserialize)]
struct GitLabOpen {
    iid: u64,
    source_branch: String,
    sha: String,
}

/// The one open change among `open` whose branch is `change`'s base.
fn pick(
    change: &ChangeHead,
    open: impl IntoIterator<Item = (u64, String, String)>,
) -> Result<Lineage> {
    let found = open
        .into_iter()
        .find(|(n, branch, _)| *n != change.number && *branch == change.base_branch);
    match found {
        Some((number, head_branch, head)) => Ok(Lineage::Stacked(Parent {
            number,
            head: CommitSha::new(&head)?,
            head_branch,
        })),
        None => Ok(Lineage::Root),
    }
}

/// The change `change` is stacked on, if its base is an open change's
/// branch. GitHub and GitLab say; Azure DevOps is not asked yet.
///
/// # Errors
/// When the code host does not answer or its answer does not read.
pub fn parent_of(host: &CodeHost, change: &ChangeHead) -> Result<Lineage> {
    match host {
        CodeHost::GitHub { slug, .. } => {
            let json = host.gh_run(&[
                "pr",
                "list",
                "-R",
                slug,
                "--state",
                "open",
                "--head",
                &change.base_branch,
                "--json",
                "number,headRefName,headRefOid",
            ])?;
            let open: Vec<GitHubOpen> =
                serde_json::from_str(&json).context("reading the open pull requests")?;
            pick(
                change,
                open.into_iter()
                    .map(|o| (o.number, o.head_ref_name, o.head_ref_oid)),
            )
        }
        CodeHost::GitLab { .. } => {
            let open: Vec<GitLabOpen> = serde_json::from_value(host.gitlab_api(&format!(
                "merge_requests?state=opened&source_branch={}",
                change.base_branch
            ))?)
            .context("reading the open merge requests")?;
            pick(
                change,
                open.into_iter().map(|o| (o.iid, o.source_branch, o.sha)),
            )
        }
        CodeHost::Azure(_) => Ok(Lineage::Unknown(
            "kitchn does not read stacks on Azure DevOps yet",
        )),
        CodeHost::Local { .. } => Ok(Lineage::Unknown("this repository has no code host")),
    }
}

/// `numbers` in review order: as given, except that a change comes after
/// the change it is stacked on when that one is listed too, so each stack
/// is read from the bottom up where its first member is listed. `parent`
/// names a change's parent.
#[must_use]
pub fn bottom_first(numbers: &[u64], parent: impl Fn(u64) -> Option<u64>) -> Vec<u64> {
    let mut out: Vec<u64> = Vec::with_capacity(numbers.len());
    for n in numbers {
        // Its chain down to the lowest listed ancestor not yet placed; a
        // cycle (which the code host never makes) ends the chain.
        let mut chain = vec![*n];
        let mut at = *n;
        while let Some(p) = parent(at).filter(|p| numbers.contains(p) && !chain.contains(p)) {
            chain.push(p);
            at = p;
        }
        for c in chain.into_iter().rev() {
            if !out.contains(&c) {
                out.push(c);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::change_head::ChangeState;

    fn sha(c: char) -> String {
        c.to_string().repeat(40)
    }

    fn change(number: u64, base: &str) -> ChangeHead {
        ChangeHead {
            number,
            title: String::new(),
            body: String::new(),
            url: String::new(),
            state: ChangeState::Open,
            head: CommitSha::new(&sha('a')).unwrap_or_else(|e| unreachable!("{e}")),
            head_branch: format!("b{number}"),
            base_branch: base.into(),
        }
    }

    #[test]
    fn a_base_that_is_an_open_change_s_branch_is_its_parent() {
        let open = vec![
            (604, "b604".to_owned(), sha('b')),
            (585, "b585".into(), sha('c')),
        ];
        let got = pick(&change(610, "b604"), open).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            got,
            Lineage::Stacked(Parent {
                number: 604,
                head: CommitSha::new(&sha('b')).unwrap_or_else(|e| unreachable!("{e}")),
                head_branch: "b604".into(),
            })
        );
    }

    #[test]
    fn a_change_on_main_or_on_its_own_branch_is_a_root() {
        let open = vec![(610, "b610".to_owned(), sha('b'))];
        assert_eq!(
            pick(&change(610, "main"), open.clone()).ok(),
            Some(Lineage::Root)
        );
        assert_eq!(pick(&change(610, "b610"), open).ok(), Some(Lineage::Root));
        assert_eq!(
            pick(&change(610, "main"), Vec::new()).ok(),
            Some(Lineage::Root)
        );
    }

    #[test]
    fn a_parent_with_a_bad_head_is_an_error() {
        let open = vec![(604, "b604".to_owned(), "nope".to_owned())];
        assert!(pick(&change(610, "b604"), open).is_err());
    }

    #[test]
    fn a_stack_is_queued_from_the_bottom() {
        // 610 on 604 on 585; 700 alone.
        let parent = |n| match n {
            610 => Some(604),
            604 => Some(585),
            _ => None,
        };
        assert_eq!(
            bottom_first(&[610, 604, 700, 585], parent),
            [585, 604, 610, 700]
        );
        assert_eq!(
            bottom_first(&[700, 610], parent),
            [700, 610],
            "parent not queued"
        );
    }

    #[test]
    fn an_empty_or_repeated_list_and_a_cycle_still_end() {
        assert!(bottom_first(&[], |_| None).is_empty());
        assert_eq!(bottom_first(&[5, 5, 6], |_| None), [5, 6]);
        let cycle = |n| Some(if n == 1 { 2 } else { 1 });
        assert_eq!(bottom_first(&[1, 2], cycle), [2, 1]);
    }

    #[test]
    fn azure_and_plain_git_cannot_say() {
        let az = CodeHost::from_repo("dev.azure.com/acme/Shop/shop-api", "gh".into());
        assert!(matches!(
            parent_of(&az, &change(1, "x")),
            Ok(Lineage::Unknown(_))
        ));
        let local = CodeHost::from_repo("local/notes", "gh".into());
        assert!(matches!(
            parent_of(&local, &change(1, "x")),
            Ok(Lineage::Unknown(_))
        ));
    }
}
