//! What the pass reads of a branch, and which of its findings count. It
//! reads a task's whole history once, page by page, and lists all it finds;
//! later runs, until the task lands, only check that list against what
//! changed. A commit is told by its patch, so a rebase, a fold or a new
//! message does not make it new.

use std::fmt::Write as _;
use std::path::Path;

use anyhow::{Context, Result, bail};
use kitchn_core::{EarlierRead, PassCommit};
use serde::{Deserialize, Serialize};

use super::{Checked, Judged, Judgement, git, short};
use crate::land_checks::Verdict;

/// The most of the commits one run of the pass gets, in bytes: the list of
/// them all and its page of `git log -p`, or later the findings to check and
/// what changed. A longer range takes several runs.
const PAGE_BYTES: usize = 100_000;

/// The most of one subject the list shows, in bytes; the page has it whole.
const SUBJECT_BYTES: usize = 120;

/// What a line of the list takes beside its hash and subject, in bytes.
const LINE_BYTES: usize = 45;

/// What the list of `commits` leaves of a page.
fn room(commits: &[PassCommit]) -> usize {
    let list = commits.iter().fold(0_usize, |sum, c| {
        sum.saturating_add(c.sha.len())
            .saturating_add(c.subject.len())
            .saturating_add(LINE_BYTES)
    });
    PAGE_BYTES.saturating_sub(list)
}

/// A commit the pass read, and its patch's id (`git patch-id`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Read {
    pub(super) sha: String,
    /// None for a commit without a diff.
    pub(super) patch: Option<String>,
}

/// The commits of `c` with their patches' ids; `scratch` is a file to use
/// meanwhile.
pub(super) fn patches(c: &Checked, scratch: &Path) -> Result<Vec<Read>> {
    const IDS: &str = "git log -p --full-index --no-color --no-ext-diff --no-textconv \"$1\" > \"$2\" && git patch-id --stable < \"$2\"";
    let at = scratch.display().to_string();
    let range = format!("{}..{}", c.target, c.head);
    let ids = crate::repo::run("sh", &["-c", IDS, "sh", &range, &at], Some(&c.wt));
    let _ = std::fs::remove_file(scratch);
    let ids = ids.context("reading the commits' patch ids")?;
    let ids: Vec<(&str, &str)> = ids.lines().filter_map(|l| l.split_once(' ')).collect();
    Ok(c.commits
        .iter()
        .map(|commit| Read {
            sha: commit.sha.clone(),
            patch: ids
                .iter()
                .find(|(_, sha)| *sha == commit.sha)
                .map(|(id, _)| (*id).to_owned()),
        })
        .collect())
}

/// `text` in pieces of at most `most` bytes, cut at line ends where a line
/// fits, else between characters. Joined, they are `text`.
fn pieces(text: &str, most: usize) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = text;
    while rest.len() > most {
        let mut cut = most;
        while !rest.is_char_boundary(cut) {
            cut = cut.saturating_sub(1);
        }
        if let Some(line) = rest.get(..cut).and_then(|r| r.rfind('\n')) {
            cut = line.saturating_add(1);
        }
        let (piece, after) = rest.split_at(cut);
        if piece.is_empty() {
            break;
        }
        out.push(piece);
        rest = after;
    }
    out.push(rest);
    out
}

/// The most the line that names a commit's part takes, in bytes, with the
/// newline a part may lack.
const PART_BYTES: usize = 60;

/// The commits' texts (hash, `git log -p`) on pages of at most `most` bytes,
/// all of each: one too long for a page goes on over the next ones, saying
/// so.
fn pages(commits: &[(String, String)], most: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut page = String::new();
    for (sha, text) in commits {
        // A part comes with a line that names it.
        let parts = if text.len() < most {
            vec![text.as_str()]
        } else {
            pieces(text, most.saturating_sub(PART_BYTES).max(1))
        };
        let of = parts.len();
        for (n, part) in (1..).zip(parts) {
            if !page.is_empty()
                && page
                    .len()
                    .saturating_add(part.len())
                    .saturating_add(PART_BYTES)
                    > most
            {
                out.push(std::mem::take(&mut page));
            }
            if of > 1 {
                let _ = writeln!(page, "(commit {}, part {n} of {of})", short(sha));
            }
            page.push_str(part);
            if !page.ends_with('\n') {
                page.push('\n');
            }
        }
    }
    if !page.is_empty() {
        out.push(page);
    }
    out
}

/// The findings in a verdict's text, without their list marker: each item
/// at the first item's indent, with the lines under it. Text with no list
/// is one finding.
pub(super) fn findings(text: &str) -> Vec<String> {
    let starts = |l: &str, word: &str| {
        l.trim_start_matches(['*', '`', '#', ' '])
            .to_lowercase()
            .starts_with(word)
    };
    let lines: Vec<&str> = text.lines().collect();
    let from = lines
        .iter()
        .position(|l| starts(l, "reasons:"))
        .or_else(|| lines.iter().position(|l| starts(l, "verdict:")))
        .map_or(0, |i| i.saturating_add(1));
    let indent = |l: &str| l.len().saturating_sub(l.trim_start().len());
    let item = |l: &str| {
        let t = l.trim_start();
        t.strip_prefix("- ")
            .or_else(|| t.strip_prefix("* "))
            .map(|t| t.trim().to_owned())
    };
    let body = || lines.iter().skip(from).filter(|l| !l.trim().is_empty());
    let Some(first) = body().find(|l| item(l).is_some()).map(|l| indent(l)) else {
        let inline = from
            .checked_sub(1)
            .and_then(|i| lines.get(i)?.split_once(':'))
            .filter(|(field, _)| starts(field, "reasons"))
            .map(|(_, rest)| rest.trim().trim_start_matches('*').trim());
        let all: Vec<&str> = inline
            .into_iter()
            .filter(|l| !l.is_empty())
            .chain(body().map(|l| l.trim()))
            .collect();
        return if all.is_empty() {
            Vec::new()
        } else {
            vec![all.join("\n")]
        };
    };
    let mut out: Vec<String> = Vec::new();
    for l in body() {
        match item(l).filter(|_| indent(l) <= first) {
            Some(new) => out.push(new),
            None => {
                if let Some(last) = out.last_mut() {
                    last.push('\n');
                    last.push_str(l.trim());
                }
            }
        }
    }
    out
}

/// Whether a verdict says all it must: a send back with no finding leaves
/// nothing to handle, or to check later.
pub(super) fn is_whole(verdict: &Verdict) -> bool {
    match verdict {
        Verdict::Pass => true,
        Verdict::SendBack(text) => !findings(text).is_empty(),
    }
}

/// A send back with these findings, as the pass writes one.
fn send_back(findings: &[String]) -> String {
    let items: Vec<String> = findings
        .iter()
        .map(|f| format!("- {}", f.replace('\n', "\n  ")))
        .collect();
    format!("Verdict: send back\nReasons:\n{}", items.join("\n"))
}

/// A finding without the number of the list it may start with (`[2] …`).
fn unnumbered(finding: &str) -> &str {
    finding
        .trim_start_matches(['*', '`'])
        .strip_prefix('[')
        .and_then(|r| r.split_once(']'))
        .filter(|(n, _)| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
        .map_or(finding, |(_, rest)| rest.trim_start())
}

/// Whether a word is a commit's hash, short or full.
fn is_hash(word: &str) -> bool {
    word.len() >= 7 && word.chars().all(|c| c.is_ascii_hexdigit())
}

/// The words of `text`, whatever its punctuation and line ends.
fn words(text: &str) -> impl Iterator<Item = String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
}

/// What a finding says, but for its number and the commits' hashes, which a
/// rewrite changes: its words, a space around each.
fn content(finding: &str) -> String {
    let said: Vec<String> = words(unnumbered(finding)).filter(|w| !is_hash(w)).collect();
    format!(" {} ", said.join(" "))
}

/// What an earlier run of the pass left a later one to check.
pub(super) struct Later {
    head: String,
    target: String,
    verdict: &'static str,
    /// Its findings, in the order they are numbered from 1.
    list: Vec<String>,
    /// Every commit the pass read since the task last landed.
    read: Vec<Read>,
}

impl Later {
    /// From the task's verdicts since it last landed; none when the pass
    /// has not read this history through yet.
    pub(super) fn of(history: &[Judged]) -> Option<Self> {
        let last = history.iter().rfind(|j| !j.read.is_empty())?;
        Some(Self {
            head: last.head.clone(),
            target: last.target.clone(),
            verdict: last.judgement.said(),
            list: match last.judgement {
                Judgement::SendBack => findings(&last.reasons)
                    .iter()
                    .map(|f| unnumbered(f).to_owned())
                    .collect(),
                Judgement::Pass | Judgement::NoVerdict | Judgement::Decided | Judgement::Landed => {
                    Vec::new()
                }
            },
            read: history.iter().flat_map(|j| j.read.clone()).collect(),
        })
    }

    /// Whether the pass read this patch before.
    fn knows(&self, patch: Option<&str>) -> bool {
        patch.is_some_and(|p| self.read.iter().any(|r| r.patch.as_deref() == Some(p)))
    }

    /// The commit a finding is on: the first one its first line names, of
    /// those landing `now` or read before.
    fn on<'a>(&'a self, now: &'a [Read], finding: &str) -> Option<&'a Read> {
        words(finding.lines().next()?)
            .filter(|w| is_hash(w))
            .find_map(|w| {
                now.iter()
                    .chain(&self.read)
                    .find(|r| r.sha.starts_with(w.as_str()))
            })
    }

    /// The finding of the list that `finding` repeats: on the same commit,
    /// saying the same. Its number alone proves nothing.
    fn repeated(&self, now: &[Read], finding: &str) -> Option<&String> {
        let on = self.on(now, finding);
        let said = content(finding);
        self.list.iter().find(|listed| {
            let same_commit = match (on, self.on(now, listed)) {
                (None, None) => true,
                (Some(a), Some(b)) => a.sha == b.sha || (a.patch.is_some() && a.patch == b.patch),
                (Some(_), None) | (None, Some(_)) => false,
            };
            let was = content(listed);
            same_commit && !was.trim().is_empty() && said.contains(&was)
        })
    }

    /// What of `finding` counts: a finding of the list it repeats, as it was
    /// given, so nothing added to it does; or a new one on a commit that
    /// lands with a patch the pass had not read. None for any other, one
    /// that names no such commit included.
    fn counted(&self, now: &[Read], finding: &str) -> Option<String> {
        if let Some(listed) = self.repeated(now, finding) {
            return Some(listed.clone());
        }
        let on = self.on(now, finding)?;
        let lands = now.iter().any(|r| r.sha == on.sha);
        (lands && !self.knows(on.patch.as_deref())).then(|| finding.to_owned())
    }

    /// For the brief: the list, and what changed since.
    fn for_brief(&self, c: &Checked, room: usize) -> EarlierRead {
        let list = self.list.iter().fold(0_usize, |sum, f| {
            sum.saturating_add(f.len()).saturating_add(LINE_BYTES)
        });
        let room = room.saturating_sub(list).max(1);
        let range = |target: &str, head: &str| format!("{target}..{head}");
        let (was, is) = (range(&self.target, &self.head), range(&c.target, &c.head));
        let command = format!("git range-diff {was} {is}");
        let changed = git(&c.wt, &[], &["range-diff", "--no-color", &was, &is]);
        let changed = match changed {
            Ok(all) => match pieces(&all, room).as_slice() {
                [one] => (*one).to_owned(),
                [first, ..] => format!("{first}\n(it goes on: read it all with `{command}`)\n"),
                [] => String::new(),
            },
            Err(e) => format!("(git could not compare them: {e:#})\n"),
        };
        EarlierRead {
            head: short(&self.head).to_owned(),
            verdict: self.verdict.to_owned(),
            findings: self.list.clone(),
            changed,
        }
    }
}

/// A message's subject as the list shows it.
fn listed_subject(message: &str) -> String {
    let subject = message.lines().next().unwrap_or_default();
    match pieces(subject, SUBJECT_BYTES).as_slice() {
        [first, _, ..] => format!("{first}…"),
        [_] | [] => subject.to_owned(),
    }
}

/// What one landing has the pass read.
pub(super) struct Reading {
    /// The commits, as they land.
    pub(super) now: Vec<Read>,
    later: Option<Later>,
}

/// What the pass's runs came to.
pub(super) struct Said {
    pub(super) judgement: Judgement,
    /// The reasons that count.
    pub(super) reasons: String,
    /// The findings that came too late to count.
    pub(super) dropped: Vec<String>,
}

impl Said {
    /// A run gave no verdict: what it said is in `kept`.
    pub(super) fn no_verdict(kept: &Path) -> Self {
        Self {
            judgement: Judgement::NoVerdict,
            reasons: format!("the pass gave no verdict: read {}", kept.display()),
            dropped: Vec::new(),
        }
    }
}

impl Reading {
    pub(super) const fn new(now: Vec<Read>, later: Option<Later>) -> Self {
        Self { now, later }
    }

    /// The commits as the brief lists them.
    pub(super) fn listed(&self, c: &Checked) -> Vec<PassCommit> {
        self.now
            .iter()
            .zip(&c.commits)
            .map(|(r, commit)| PassCommit {
                sha: short(&r.sha).to_owned(),
                subject: listed_subject(&commit.message),
                read_before: self
                    .later
                    .as_ref()
                    .is_some_and(|l| l.knows(r.patch.as_deref())),
            })
            .collect()
    }

    /// The earlier verdict for a later run's brief, which lists `commits`.
    pub(super) fn earlier(&self, c: &Checked, commits: &[PassCommit]) -> Option<EarlierRead> {
        self.later.as_ref().map(|l| l.for_brief(c, room(commits)))
    }

    /// The logs to read, one run of the pass for each: every page of the
    /// range the first time; later, none but what changed ([`Self::earlier`]).
    /// Each leaves room for the list of `commits`.
    pub(super) fn logs(&self, c: &Checked, commits: &[PassCommit]) -> Result<Vec<String>> {
        if self.later.is_some() {
            return Ok(vec![String::new()]);
        }
        let texts = self
            .now
            .iter()
            .map(|r| {
                let args = ["log", "-1", "-p", "--no-color", "--no-ext-diff", &r.sha];
                Ok((r.sha.clone(), git(&c.wt, &[], &args)?))
            })
            .collect::<Result<Vec<_>>>()?;
        let pages = pages(&texts, room(commits));
        if pages.is_empty() {
            bail!("no commits for the pass to read");
        }
        Ok(pages)
    }

    /// What the runs' final messages come to: a send back when one is, with
    /// every finding that counts.
    pub(super) fn settle(&self, verdicts: &[Verdict]) -> Said {
        let mut sent_back = false;
        let mut kept = Vec::new();
        let mut dropped = Vec::new();
        for verdict in verdicts {
            match verdict {
                Verdict::Pass => {}
                Verdict::SendBack(text) => {
                    let said = findings(text);
                    // Only findings that do not count undo a send back.
                    sent_back |= said.is_empty();
                    for finding in said {
                        let counts = match &self.later {
                            Some(l) => l.counted(&self.now, &finding),
                            None => Some(finding.clone()),
                        };
                        match counts {
                            Some(f) if kept.contains(&f) => {}
                            Some(f) => kept.push(f),
                            None => dropped.push(finding),
                        }
                    }
                }
            }
        }
        let (judgement, reasons) = if sent_back || !kept.is_empty() {
            (Judgement::SendBack, send_back(&kept))
        } else {
            (Judgement::Pass, String::new())
        };
        Said {
            judgement,
            reasons,
            dropped,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{Kit, land_deciding, sh};
    use super::super::{Outcome, judged};
    use super::*;

    fn read(sha: &str, patch: &str) -> Read {
        Read {
            sha: sha.repeat(8),
            patch: Some(patch.into()),
        }
    }

    fn later(list: &[&str], reads: Vec<Read>) -> Later {
        Later {
            head: "h".into(),
            target: "t".into(),
            verdict: "send back",
            list: list.iter().map(|f| (*f).to_owned()).collect(),
            read: reads,
        }
    }

    #[test]
    fn a_long_range_is_paged_whole() {
        let texts = [
            ("a".repeat(40), "commit a\n+one\n".to_owned()),
            (
                "b".repeat(40),
                format!("commit b\n{}", "+line é\n".repeat(20)),
            ),
            ("c".repeat(40), "commit c\n+three\n".to_owned()),
        ];
        let pages = pages(&texts, 100);
        assert!(pages.len() > 3, "{pages:?}");
        let all: String = pages
            .iter()
            .flat_map(|p| p.split_inclusive('\n'))
            .filter(|l| !l.starts_with("(commit "))
            .collect();
        let want: String = texts.iter().map(|(_, t)| t.as_str()).collect();
        assert_eq!(all, want, "every line, in order");
        assert!(
            pages[1].starts_with("(commit bbbbbbbbbbbb, part 1 of "),
            "{pages:?}"
        );
        // What fits stays on one page, and an empty range has none.
        assert_eq!(super::pages(&texts, 10_000), [want]);
        assert_eq!(super::pages(&[], 10), [] as [String; 0]);
    }

    #[test]
    fn a_line_longer_than_a_page_is_cut_between_characters() {
        let text = "é".repeat(10);
        let parts = pieces(&text, 5);
        assert!(parts.iter().all(|p| p.len() <= 5), "{parts:?}");
        assert_eq!(parts.concat(), text);
        assert_eq!(pieces("", 5), [""]);
    }

    #[test]
    fn findings_are_the_items_with_the_lines_under_them() {
        assert_eq!(
            findings("Verdict: send back\nReasons:\n- abc: one\n  more\n  - sub\n\n* def: two\n"),
            ["abc: one\nmore\n- sub", "def: two"]
        );
        assert_eq!(
            findings("Verdict: send back\nIt is all wrong."),
            ["It is all wrong."]
        );
        assert_eq!(
            findings("Verdict: send back\n**Reasons:** two things in one"),
            ["two things in one"]
        );
        assert_eq!(
            findings("Verdict: send back\nReasons:\n"),
            [] as [String; 0]
        );
        let back = findings("Reasons:\n- a\n  b\n- c");
        assert_eq!(findings(&send_back(&back)), back, "written and read alike");
        assert_eq!(unnumbered("**[2]** abc: x"), "** abc: x");
        assert_eq!(unnumbered("[x] abc"), "[x] abc");
    }

    #[test]
    fn a_later_finding_counts_only_as_a_repeat_or_on_a_new_patch() {
        let listed = "aaaaaaaa feat: a: no reason given";
        let l = later(
            &[listed, "the history reads backwards"],
            vec![
                read("aaaaa", "pa"),
                read("bbbbb", "pb"),
                read("ccccc", "pc"),
            ],
        );
        // Reworded, rebased and rewritten: a and b keep their patches.
        let now = [
            read("11111", "pa"),
            read("22222", "pb"),
            read("33333", "new"),
        ];
        let counted = |f: &str| l.counted(&now, f);
        // The same commit and the same words, numbered or not, under its new
        // or old hash; what is added to it does not count.
        for again in [
            "[1] 11111111 feat: a: no reason given",
            "aaaaaaaa feat: a: No reason\ngiven.",
            "[1] 11111111 feat: a: no reason given; and split it",
        ] {
            assert_eq!(counted(again).as_deref(), Some(listed), "{again}");
        }
        assert_eq!(
            counted("[2] the history reads backwards").as_deref(),
            Some("the history reads backwards")
        );
        for new in [
            "[1] 22222222 feat: b: split it",
            "[1] 22222222 feat: a: no reason given",
            "[1] 11111111 feat: a: split it",
            "11111111 feat: a: split it",
            "bbbbbbbb feat: b: split it",
            "[1] no reason given",
            "two commits belong together",
            "ccccccc feat: c: two changes",
            "4444444 feat: d: two changes",
        ] {
            assert_eq!(counted(new), None, "{new}");
        }
        let on_new = "33333333 feat: c: two changes";
        assert_eq!(counted(on_new).as_deref(), Some(on_new));
    }

    #[test]
    fn a_page_of_the_longest_list_is_bounded_and_whole() {
        let subject = format!("feat: {}", "é".repeat(66));
        let commits: Vec<PassCommit> = (0..super::super::MAX_COMMITS)
            .map(|n| PassCommit {
                sha: format!("{n:012x}"),
                subject: listed_subject(&subject),
                read_before: true,
            })
            .collect();
        let texts: Vec<(String, String)> = commits
            .iter()
            .map(|c| {
                (
                    c.sha.clone(),
                    format!("commit {}\n{}", c.sha, "+a line\n".repeat(200)),
                )
            })
            .collect();
        let pages = pages(&texts, room(&commits));
        let all: String = pages
            .iter()
            .flat_map(|p| p.split_inclusive('\n'))
            .filter(|l| !l.starts_with("(commit "))
            .collect();
        let want: String = texts.iter().map(|(_, t)| t.as_str()).collect();
        assert!(all == want, "{} of {} bytes", all.len(), want.len());
        let briefs = kitchn_core::Briefs::new().unwrap_or_else(|e| unreachable!("{e}"));
        let render = |commits: &[PassCommit], log: &str| {
            let brief = kitchn_core::PassBrief {
                subject: "shop-basket".into(),
                worktree: "/w".into(),
                onto: "main".into(),
                target: "a".repeat(40),
                head: "b".repeat(40),
                count: commits.len(),
                role_card: String::new(),
                commits: commits.to_vec(),
                page: 1,
                pages: pages.len(),
                log: log.to_owned(),
                earlier: None,
            };
            briefs
                .render("pass.md", &brief, &kitchn_core::Notes::default())
                .unwrap_or_else(|e| unreachable!("{e}"))
                .len()
        };
        let empty = render(&[], "");
        for page in &pages {
            let len = render(&commits, page).saturating_sub(empty);
            assert!(len <= PAGE_BYTES, "{len} bytes of commits on a page");
        }
    }

    #[test]
    fn the_pages_findings_make_one_verdict() {
        let back = |f: &str| Verdict::SendBack(format!("Verdict: send back\nReasons:\n- {f}"));
        let first = Reading::new(vec![read("aaaaa", "pa")], None);
        let said = first.settle(&[back("aaaaaaaa: one"), Verdict::Pass, back("two")]);
        assert_eq!(said.judgement, Judgement::SendBack);
        assert_eq!(
            said.reasons,
            "Verdict: send back\nReasons:\n- aaaaaaaa: one\n- two"
        );
        assert_eq!(said.dropped, [] as [String; 0]);
        let said = first.settle(&[Verdict::Pass, Verdict::Pass]);
        assert_eq!(
            (said.judgement, said.reasons.as_str()),
            (Judgement::Pass, "")
        );
        assert!(!is_whole(&Verdict::SendBack("Verdict: send back".into())));
    }

    fn sha(k: &Kit, rev: &str) -> String {
        sh(&k.wt, &["rev-parse", "--short=12", rev])
    }

    const WHY: &str = "\n\nShoppers asked for it.";

    #[test]
    fn a_second_run_gets_the_list_and_what_changed_and_adds_nothing_old() {
        let k = Kit::new();
        k.commit("lamp.txt", "lamp\n", "feat(shop): add a lamp");
        k.reviewed();
        let back = format!(
            "Verdict: send back\nReasons:\n- {} feat(shop): add a lamp: no reason given",
            sha(&k, "HEAD")
        );
        let (out, first) = land_deciding(&k, false, None, &back);
        assert_eq!(out, Outcome::SentBack(back));
        let first = first.unwrap_or_else(|| unreachable!("the pass ran"));
        assert!(
            first.earlier.is_none() && first.log.contains("+lamp"),
            "{first:?}"
        );
        assert!(first.commits.iter().all(|c| !c.read_before));

        // Only the message changes; the pass turns to the basket instead.
        sh(
            &k.wt,
            &[
                "commit",
                "-q",
                "--amend",
                "-m",
                &format!("feat(shop): add a lamp{WHY}"),
            ],
        );
        k.reviewed();
        let new = format!(
            "Verdict: send back\nReasons:\n- {} feat(shop): add the basket: split it",
            sha(&k, "HEAD~1")
        );
        let (out, second) = land_deciding(&k, false, None, &new);
        assert!(matches!(out, Outcome::Landed(_)), "{out:?}");
        let second = second.unwrap_or_else(|| unreachable!("the pass ran"));
        assert!(second.commits.iter().all(|c| c.read_before), "{second:?}");
        assert_eq!(second.log, "");
        let earlier = second
            .earlier
            .unwrap_or_else(|| unreachable!("a later run"));
        assert_eq!(earlier.findings.len(), 1);
        assert!(earlier.findings[0].ends_with("no reason given"));
        assert!(
            earlier.changed.contains("Shoppers asked for it."),
            "{}",
            earlier.changed
        );
    }

    #[test]
    fn a_listed_finding_not_handled_and_a_new_one_on_a_new_patch_still_block() {
        let k = Kit::new();
        let back = format!(
            "Verdict: send back\nReasons:\n- {} feat(shop): add the basket: split it",
            sha(&k, "HEAD")
        );
        land_deciding(&k, true, None, &back);
        // Nothing changed: the same finding stands, numbered or not.
        assert!(matches!(
            land_deciding(&k, true, None, &back).0,
            Outcome::SentBack(_)
        ));
        let k = Kit::new();
        land_deciding(&k, true, None, "Verdict: pass");
        k.commit("rug.txt", "rug\n", "feat(shop): add a rug");
        k.reviewed();
        let new = format!(
            "Verdict: send back\nReasons:\n- {} feat(shop): add a rug: no reason\n- {} feat(shop): add the basket: split it",
            sha(&k, "HEAD"),
            sha(&k, "HEAD~1")
        );
        let Outcome::SentBack(why) = land_deciding(&k, true, None, &new).0 else {
            unreachable!("a new patch may be sent back")
        };
        assert!(why.contains("a rug") && !why.contains("basket"), "{why}");
    }

    #[test]
    fn a_run_without_a_verdict_read_nothing_and_a_landing_starts_afresh() {
        let k = Kit::new();
        land_deciding(&k, true, None, "Verdict: send back\nReasons:\n");
        let (out, again) = land_deciding(&k, false, None, "Verdict: pass");
        assert!(
            again.is_some_and(|b| b.earlier.is_none()),
            "still the full read"
        );
        assert!(matches!(out, Outcome::Landed(_)), "{out:?}");
        k.commit("rug.txt", "rug\n", &format!("feat(shop): add a rug{WHY}"));
        k.reviewed();
        let (_, next) = land_deciding(&k, true, None, "Verdict: pass");
        assert!(next.is_some_and(|b| b.earlier.is_none() && b.log.contains("+rug")));
        let history = judged(&k.home, &k.cook.id).unwrap_or_else(|e| unreachable!("{e:#}"));
        let said: Vec<_> = history.iter().map(|j| j.judgement).collect();
        assert_eq!(
            said,
            [
                Judgement::NoVerdict,
                Judgement::Pass,
                Judgement::Landed,
                Judgement::Pass
            ]
        );
    }
}
