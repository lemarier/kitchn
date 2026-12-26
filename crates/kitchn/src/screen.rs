//! What a pane shows, read from its text: an agent's empty prompt, or
//! something a typed line would be lost in or would answer.
//!
//! Every line kitchn types into an agent's pane passes here first. Claude
//! Code and Codex draw their prompt as one box: the prompt mark (`❯`, `›`)
//! between two rules, then a few status lines. On a terminal that tells it
//! its background colour, Codex shades the box instead: a blank row, the
//! mark's row, a blank row, all on one background, with the status lines
//! right below. Messages sent earlier are shaded with the same mark, so
//! only the lowest band counts, and only with a status line touching it: a
//! sent message has a blank row under it. Plain text shows no background,
//! so a screen it does not settle is read again with its styles.
//!
//! A dialog takes the box's place and ends in a line naming its keys
//! ("enter to confirm · esc to cancel", "esc to close"). A screen that is
//! none of these is [`Showing::Unknown`]
//! and counts as busy: a line that waits can still be typed later, one typed
//! into a dialog is gone, or has answered it. The look and the keys that
//! follow it are under the pane's own lock ([`crate::pane_lock`]).
//!
//! The box shows while the agent works too: a line entered then is queued by
//! the agent itself, which runs its prompt hook at once.
//!
//! A line counts as entered once the agent is seen taking it: Codex takes
//! text typed in one burst as a paste and the Enter right after it as a new
//! line, so Enter is pressed again, a few times at most, while it stays. A
//! line typed and not seen taken is [`NotSent`], and never typed again.

use std::fmt;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use kitchn_core::{BlockId, Home, Rex, RexCli, TaskId};
use serde::{Deserialize, Serialize};

use crate::dialog::{FOOTERS, Prompt, SELECTED};
use crate::pane_lock::PaneLock;

mod rows;

use rows::Row;

/// How many of the pane's last lines are read.
pub const LINES: usize = 80;

/// The most lines of text under the prompt box: status lines and the like.
const BELOW_PROMPT: usize = 8;

/// The most lines between two rules read as a prompt box by the mark alone.
/// Past them its other lines must be indented as a draft's are, or it is
/// output that happens to stand between rules; and it is never empty.
const BOX_LINES: usize = 40;

/// How many of the last lines of text may hold a dialog's keys.
const FOOTER_LINES: usize = 3;

/// The fewest `─` of a prompt box's rule.
const RULE: usize = 10;

/// How long a pane is given to redraw before it is read again.
const SETTLE: Duration = Duration::from_millis(250);

/// The most Enters pressed to send one typed line ([`submitted`]).
pub const ENTERS: u32 = 4;

/// How long a line waits for a prompt before it is queued.
pub const PROMPT_WAIT: Duration = Duration::from_secs(3);

/// The most keys pressed to answer one resume question.
const RESUME_KEYS: u32 = 8;

/// The most lines of text its options take, right above its keys.
const RESUME_OPTIONS: usize = 6;

/// How long an agent that just started must keep showing an empty prompt:
/// Claude draws one before it asks how to resume.
const STEADY: Duration = Duration::from_millis(1500);

/// The most looks at a pane for the last key to show.
const REDRAW_LOOKS: u32 = 8;

/// The marks agents draw at the start of their prompt.
const PROMPT_MARKS: [char; 2] = ['❯', '›'];

/// Text agents show in an empty prompt, drawn dim; typed text is not.
const PLACEHOLDERS: [&str; 2] = [
    "Press up to edit queued messages",
    "Ask Codex to do anything",
];

/// Keys a dialog names with esc, other than a turn's "esc to interrupt".
const ESCAPES: [&str; 12] = [
    "esc to close",
    "esc to cancel",
    "esc to exit",
    "esc to go back",
    "esc to dismiss",
    "esc to skip",
    "esc close",
    "esc cancel",
    "esc back",
    "esc dismiss",
    "esc skip",
    "esc exit",
];

/// What a pane shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Showing {
    /// The agent's prompt, empty: a line can be typed.
    Prompt,
    /// The agent's prompt with text nobody has sent.
    Draft(String),
    /// A dialog over the prompt.
    Dialog(Kind),
    /// None of these: a shell, an agent starting, a screen not known.
    Unknown,
}

/// Which dialog covers the prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Claude asks how to resume a long conversation.
    Resume {
        /// Whether "Resume full session" is the option selected.
        full_selected: bool,
    },
    /// Codex offers to update itself.
    Update,
    /// A question with numbered options.
    Question,
    /// A permission prompt.
    Permission,
    /// The agent asks whether to trust the folder it runs in.
    Trust,
    /// A card to read and close, such as an announcement or the help.
    Card,
    /// Any other dialog.
    Other,
}

/// Why a line is not typed now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Busy {
    /// A dialog covers the prompt.
    Dialog,
    /// The prompt holds text someone has not sent.
    Draft,
    /// No prompt kitchn knows is on the screen.
    NoPrompt,
    /// The pane is closed.
    Closed,
    /// Another kitchn types into it, or waits for it to start.
    Writer,
    /// The agent has not started its turn on the line before this one.
    Untaken,
}

impl fmt::Display for Busy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Dialog => "the pane shows a dialog",
            Self::Draft => "the pane's prompt holds unsent text",
            Self::NoPrompt => "the pane shows no empty prompt",
            Self::Closed => "the pane is closed",
            Self::Writer => "another kitchn is using the pane",
            Self::Untaken => "the agent has not taken the line before it yet",
        })
    }
}

/// Whether a line can be typed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub enum Look {
    /// An empty prompt.
    Free,
    /// Something else.
    Busy(Busy),
}

/// What `rows`, a pane's last ones, show. A placeholder reads as a draft
/// unless its row is known to be dim, and a shaded prompt only with its
/// styles: [`read`] gets them when they matter.
fn classify(rows: &[Row]) -> Showing {
    if let Some(field) = ruled(rows).or_else(|| shaded(rows)) {
        let empty =
            field.text.is_empty() || (field.dim && PLACEHOLDERS.contains(&field.text.as_str()));
        return if empty && !field.long {
            Showing::Prompt
        } else {
            Showing::Draft(field.text)
        };
    }
    let lines: Vec<&str> = rows.iter().map(|r| r.text.as_str()).collect();
    dialog(&lines).map_or(Showing::Unknown, Showing::Dialog)
}

/// What an agent's prompt holds.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Field {
    /// Its text on one line, without the mark.
    text: String,
    /// Whether all of it is drawn dim.
    dim: bool,
    /// Whether it takes more rows than an empty prompt does, or its top is
    /// above the rows read and `text` may be only its end: it is never empty.
    long: bool,
}

impl Field {
    /// The field in `rows`, the first of which starts with the prompt mark.
    fn of(rows: &[Row]) -> Option<Self> {
        let (first, rest) = rows.split_first()?;
        let text = after_mark(&first.text)?;
        let rest_text = rest.iter().map(|r| r.text.as_str());
        Some(Self {
            text: squash(std::iter::once(text).chain(rest_text)),
            dim: rows.iter().filter(|r| !r.text.is_empty()).all(|r| r.dim),
            long: false,
        })
    }
}

/// What follows the prompt mark `line` starts with; `None` without one.
fn after_mark(line: &str) -> Option<&str> {
    line.strip_prefix(PROMPT_MARKS)
        .filter(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
}

/// Whether `below`, the rows under a prompt box, can be its status lines:
/// few, and none naming a dialog's keys.
fn status_lines(below: &[Row]) -> bool {
    let mut text = below.iter().filter(|r| !r.text.is_empty());
    text.clone().count() <= BELOW_PROMPT && !text.any(|r| names_dialog_keys(&r.text))
}

/// The prompt box between the last two rules of the screen; `None` when no
/// box is there or a dialog's keys stand under it. A draft can be longer
/// than [`BOX_LINES`], or than what is read: it is still not sent.
fn ruled(rows: &[Row]) -> Option<Field> {
    let bottom = rows.iter().rposition(|r| is_rule(&r.text))?;
    if !status_lines(rows.get(bottom.saturating_add(1)..)?) {
        return None;
    }
    let above = rows.get(..bottom)?;
    let Some(top) = above.iter().rposition(|r| is_rule(&r.text)) else {
        return ruled_cut(rows, bottom);
    };
    let inside = above.get(top.saturating_add(1)..)?;
    let long = inside.len() > BOX_LINES;
    if long && !inside.iter().skip(1).all(indented) {
        return None;
    }
    Some(Field {
        long,
        ..Field::of(inside)?
    })
}

/// The end of a prompt box whose top rule is above the rows read, its bottom
/// one the only rule in them, at `bottom`. `None` unless the rows are as many
/// as are read and nothing else stands at the pane's edge, under the box
/// either: agents mark all they say there, and a shaded prompt too.
fn ruled_cut(rows: &[Row], bottom: usize) -> Option<Field> {
    let (first, rest) = rows.get(..bottom)?.split_first()?;
    let below = rows.get(bottom.saturating_add(1)..)?;
    let mark = after_mark(&first.text);
    if rows.len() < LINES
        || !(mark.is_some() || indented(first))
        || !rest.iter().chain(below).all(indented)
    {
        return None;
    }
    let text = std::iter::once(mark.unwrap_or(&first.text));
    Some(Field {
        text: squash(text.chain(rest.iter().map(|r| r.text.as_str()))),
        dim: false,
        long: true,
    })
}

/// Whether nothing stands at the pane's edge in a row, as in every row of a
/// draft but its first.
fn indented(row: &Row) -> bool {
    row.text.is_empty() || row.text.starts_with(' ')
}

/// The prompt box drawn as the lowest band of rows on one background;
/// `None` when that band is something else, or a dialog's keys stand under
/// it. However long its text is, it is the prompt's: a line that fills the
/// screen is still not sent.
fn shaded(rows: &[Row]) -> Option<Field> {
    let bottom = rows.iter().rposition(|r| r.shade.is_some())?;
    let below = rows.get(bottom.saturating_add(1)..)?;
    // A message sent earlier has a blank row, or nothing, under its band.
    if below.first()?.text.is_empty() || !status_lines(below) {
        return None;
    }
    let shade = rows.get(bottom)?.shade;
    let top = rows
        .get(..bottom)?
        .iter()
        .rposition(|r| r.shade != shade)
        .map_or(0, |at| at.saturating_add(1));
    let band = rows.get(top..=bottom)?;
    let [above, inside @ .., under] = band else {
        return None;
    };
    if !under.text.is_empty() {
        return None;
    }
    let whole = above.text.is_empty().then_some(inside).and_then(Field::of);
    if whole.is_some() || top > 0 {
        return whole;
    }
    // It reaches the first row read: a draft too long to see its top.
    let first = after_mark(&above.text).unwrap_or(&above.text);
    let rest = band.iter().skip(1).map(|r| r.text.as_str());
    Some(Field {
        text: squash(std::iter::once(first).chain(rest)),
        dim: false,
        long: true,
    })
}

/// Whether the styles of `rows`, read as plain text, could change what they
/// `show`: a placeholder may be text someone typed, and a prompt mark under
/// a row with no text may stand in a shaded box, whatever else the screen
/// looks like (a draft can name a dialog's keys). So may one in the first
/// row, and a screen full of indented rows can be the end of a long draft.
fn needs_styles(rows: &[Row], show: &Showing) -> bool {
    // Codex's dots may stand in any blank of its box, next to the mark too.
    let blanked = |r: &Row| r.text.replace(rows::is_sparkle, " ");
    match show {
        Showing::Prompt => false,
        Showing::Draft(text) => PLACEHOLDERS.contains(&text.as_str()),
        Showing::Dialog(_) | Showing::Unknown => cut_draft(rows) || rows.windows(2).any(|pair| {
            matches!(pair, [above, row] if blanked(above).trim().is_empty() && after_mark(&blanked(row)).is_some())
        }),
    }
}

/// Whether `rows`, read as plain text, may be a draft whose top is above
/// them: its mark in the first row, or as many rows as are read with
/// nothing at the pane's edge, where agents mark all they say.
fn cut_draft(rows: &[Row]) -> bool {
    let Some((first, rest)) = rows.split_first() else {
        return false;
    };
    after_mark(&first.text).is_some()
        || (rows.len() >= LINES && indented(first) && rest.iter().all(indented))
}

/// `lines` as one line, single-spaced.
fn squash<'a>(lines: impl Iterator<Item = &'a str>) -> String {
    lines
        .flat_map(str::split_whitespace)
        .collect::<Vec<_>>()
        .join(" ")
}

/// Whether a line is a rule of the prompt box (a title may stand in it).
fn is_rule(line: &str) -> bool {
    line.starts_with("──")
        && line.ends_with('─')
        && line.chars().filter(|c| *c == '─').count() >= RULE
}

/// Whether a line names the keys of a dialog.
fn names_dialog_keys(line: &str) -> bool {
    let line = line.to_lowercase();
    ESCAPES.iter().any(|k| line.contains(k)) || FOOTERS.iter().any(|k| line.contains(k))
}

/// Whether `screen` ends in a line naming a dialog's keys: some dialog
/// covers the prompt, known or not.
#[must_use]
pub fn ends_in_dialog(screen: &str) -> bool {
    let lines: Vec<&str> = screen.lines().map(str::trim_end).collect();
    asked(&lines).is_some()
}

/// The dialog at the bottom of the screen, if its keys are there. Only its
/// own lines are read: an answered dialog may still stand above it.
fn dialog(lines: &[&str]) -> Option<Kind> {
    let (start, keys) = asked(lines)?;
    let footer = lines.get(keys)?.to_lowercase();
    if let Some(full_selected) = resume_question(lines.get(start..keys)?) {
        return Some(Kind::Resume { full_selected });
    }
    if update_offer(lines.get(start..keys)?) {
        return Some(Kind::Update);
    }
    if trust_question(lines.get(start..keys)?).is_some() {
        return Some(Kind::Trust);
    }
    if let Some(d) = crate::dialog::parse(&lines.get(start..)?.join("\n")) {
        return Some(match d.prompt {
            Prompt::Question => Kind::Question,
            Prompt::Permission => Kind::Permission,
        });
    }
    Some(
        if footer.contains("esc to close") || footer.contains("esc close") {
            Kind::Card
        } else {
            Kind::Other
        },
    )
}

/// Where the dialog at the bottom of the screen starts, and the line that
/// names its keys.
fn asked(lines: &[&str]) -> Option<(usize, usize)> {
    let keys = lines
        .iter()
        .enumerate()
        .rev()
        .filter(|(_, l)| !l.is_empty())
        .take(FOOTER_LINES)
        .find_map(|(at, l)| names_dialog_keys(l).then_some(at))?;
    let start = lines
        .get(..keys)?
        .iter()
        .rposition(|l| names_dialog_keys(l))
        .map_or(0, |at| at.saturating_add(1));
    Some((start, keys))
}

/// An agent's question whether to trust a folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustAsked {
    /// The path of the folder a yes trusts, as the screen's lines hold it.
    path: Vec<String>,
    /// Whether the option that trusts it is the one selected.
    pub yes_selected: bool,
}

/// The most line breaks a path is read across.
const PATH_BREAKS: usize = 6;

impl TrustAsked {
    /// Every path the screen may mean. Its line breaks are not the path's,
    /// but a break on a space hides that space, so each is read both ways;
    /// every other character stands as shown. None for a path wrapped over
    /// more lines than [`PATH_BREAKS`] allows.
    #[must_use]
    pub fn readings(&self) -> Vec<String> {
        let Some((first, rest)) = self.path.split_first() else {
            return Vec::new();
        };
        if rest.len() > PATH_BREAKS {
            return Vec::new();
        }
        rest.iter().fold(vec![first.clone()], |read, line| {
            read.iter()
                .flat_map(|so_far| [format!("{so_far}{line}"), format!("{so_far} {line}")])
                .collect()
        })
    }
}

/// The folder-trust question at the bottom of `screen`, if that is what it
/// shows.
#[must_use]
pub fn trust_asked(screen: &str) -> Option<TrustAsked> {
    let lines: Vec<&str> = screen.lines().map(str::trim_end).collect();
    let (start, keys) = asked(&lines)?;
    trust_question(lines.get(start..keys)?)
}

/// The folder-trust question in `lines`, those above a dialog's keys.
/// Claude Code names the folder, or a worktree's main checkout with
/// "Opened from <worktree>" under it; Codex names the folder, then for a
/// worktree the "repository root" its answer applies to.
fn trust_question(lines: &[&str]) -> Option<TrustAsked> {
    let text = |l: &&str| l.trim_start_matches([' ', '│']).to_owned();
    let at = |starts: &[&str]| {
        lines
            .iter()
            .rposition(|l| starts.iter().any(|s| text(l).starts_with(s)))
    };
    let option = |label: &str| {
        lines.iter().rev().find_map(|l| {
            let l = l.trim_start();
            l.trim_start_matches(SELECTED)
                .trim_start_matches(|c: char| c.is_whitespace() || c.is_ascii_digit() || c == '.')
                .starts_with(label)
                .then(|| l.starts_with(SELECTED))
        })
    };
    let between = |from: usize, to: usize| -> Option<Vec<String>> {
        let path: Vec<String> = lines
            .get(from.saturating_add(1)..to)?
            .iter()
            .map(text)
            .filter(|l| !l.is_empty())
            .collect();
        (!path.is_empty()).then_some(path)
    };
    if let Some(yes_selected) = option("Yes, I trust this ") {
        let title = at(&["Trust this folder?", "Trust this repository?"])?;
        let end = at(&["Opened from "]).or_else(|| at(&["Files here can run code"]))?;
        return Some(TrustAsked {
            path: between(title, end)?,
            yes_selected,
        });
    }
    let yes_selected = option("Trust and continue")?;
    let mut path = between(at(&["Folder access"])?, at(&["Trust this folder?"])?)?;
    if path.iter().any(|l| l.starts_with("Note:")) {
        // The note ends in "the repository root:", then names it.
        let root = path.iter().rposition(|l| l.ends_with("root:"))?;
        path = path.split_off(root.saturating_add(1));
    }
    Some(TrustAsked { path, yes_selected })
}

/// Whether `lines`, those above a dialog's keys, are Codex's offer to update
/// itself.
fn update_offer(lines: &[&str]) -> bool {
    let has = |text: &str| {
        lines.iter().any(|l| {
            l.trim_start_matches(|c: char| {
                c.is_whitespace() || c.is_ascii_digit() || c == '.' || SELECTED.contains(&c)
            })
            .starts_with(text)
        })
    };
    has("Update available") && has("Update now") && has("Skip until next version")
}

/// Claude's resume question in `lines`, those above a dialog's keys:
/// whether its "Resume full session" option is the one selected. `None`
/// unless its options are the ones right above the keys.
fn resume_question(lines: &[&str]) -> Option<bool> {
    let start = lines
        .iter()
        .rposition(|l| is_rule(l))
        .map_or(0, |at| at.saturating_add(1));
    let lines: Vec<&str> = lines
        .get(start..)?
        .iter()
        .copied()
        .filter(|l| !l.is_empty())
        .collect();
    let option = |label: &str| {
        lines.iter().rev().take(RESUME_OPTIONS).find_map(|l| {
            let l = l.trim_start();
            let text = l
                .trim_start_matches(SELECTED)
                .trim_start()
                .trim_start_matches(|c: char| c.is_ascii_digit() || c == '.')
                .trim_start();
            text.starts_with(label).then(|| l.starts_with(SELECTED))
        })
    };
    option("Resume from summary")?;
    option("Resume full session")
}

/// What `block` shows now; `None` when it is closed. One Rex call when
/// plain text settles it, two when its styles are needed ([`read`]).
///
/// # Errors
/// When Rex cannot read it.
pub fn showing(rex: &RexCli, block: &BlockId) -> kitchn_core::Result<Option<Showing>> {
    match rex.screen_tail(block, LINES)? {
        Some(screen) => read(rex, block, &screen),
        None => Ok(None),
    }
}

/// What `block` shows, given `screen`, its last [`LINES`] lines just read
/// as plain text: an empty box, a draft or a dialog between or under rules
/// is settled by it. Anything with a prompt mark that may stand in a shaded
/// box, and a placeholder, costs one more Rex call, for the same lines with
/// their styles. `None` when the pane closed meanwhile.
///
/// # Errors
/// When Rex cannot read it.
pub fn read(rex: &RexCli, block: &BlockId, screen: &str) -> kitchn_core::Result<Option<Showing>> {
    let rows = rows::plain(screen);
    let shown = classify(&rows);
    if !needs_styles(&rows, &shown) {
        return Ok(Some(shown));
    }
    Ok(rex
        .screen_vt(block)?
        .map(|vt| classify(&rows::styled(&vt, LINES))))
}

/// Whether a line can be typed into `block`, looking again for up to
/// `patience` while it cannot.
///
/// # Errors
/// When Rex cannot read it.
pub fn free(rex: &RexCli, block: &BlockId, patience: Duration) -> kitchn_core::Result<Look> {
    let until = Instant::now() + patience;
    loop {
        let busy = match showing(rex, block)? {
            Some(Showing::Prompt) => return Ok(Look::Free),
            Some(Showing::Draft(_)) => Busy::Draft,
            Some(Showing::Dialog(_)) => Busy::Dialog,
            Some(Showing::Unknown) => Busy::NoPrompt,
            None => return Ok(Look::Busy(Busy::Closed)),
        };
        if Instant::now() >= until {
            return Ok(Look::Busy(busy));
        }
        std::thread::sleep(SETTLE);
    }
}

/// What typing a line came to.
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub enum Typed {
    /// Typed, entered, and taken: the prompt no longer holds it.
    Entered {
        /// Once the text stood in the prompt, just before its Enter (UTC,
        /// to the nanosecond): a turn that started earlier is not on it, and
        /// a report written earlier does not answer it.
        at: String,
    },
    /// Not typed, and why.
    Busy(Busy),
}

/// Types `text` and Enter into `block` when its prompt is empty, else
/// nothing, and sees the agent take it. Text already in the prompt is
/// never cleared, whoever left it.
///
/// # Errors
/// When Rex cannot read the pane or refuses a key: a refused Enter leaves
/// the text in the prompt. [`NotSent`] when the text was typed but the
/// agent was not seen to take it.
pub fn type_line(home: &Home, rex: &RexCli, block: &BlockId, text: &str) -> Result<Typed> {
    enter(home, rex, block, text, None)
}

/// [`type_line`] for a message `task`'s agent marks read by its next turn:
/// not typed while the turn on the line before it is still to start.
///
/// # Errors
/// As [`type_line`].
pub fn type_message(
    home: &Home,
    rex: &RexCli,
    block: &BlockId,
    text: &str,
    task: &TaskId,
) -> Result<Typed> {
    enter(home, rex, block, text, Some(task))
}

fn enter(
    home: &Home,
    rex: &RexCli,
    block: &BlockId,
    text: &str,
    receipt: Option<&TaskId>,
) -> Result<Typed> {
    debug_assert!(!home.held_here(), "typing under the house lock");
    let Some(pane) = PaneLock::take(home, block)? else {
        return Ok(Typed::Busy(Busy::Writer));
    };
    if let Some(task) = receipt
        && !pane.last_line_taken(home, task)?
    {
        return Ok(Typed::Busy(Busy::Untaken));
    }
    match showing(rex, block)? {
        Some(Showing::Prompt) => {}
        Some(Showing::Draft(_)) => return Ok(Typed::Busy(Busy::Draft)),
        Some(Showing::Dialog(_)) => return Ok(Typed::Busy(Busy::Dialog)),
        Some(Showing::Unknown) => return Ok(Typed::Busy(Busy::NoPrompt)),
        None => return Ok(Typed::Busy(Busy::Closed)),
    }
    rex.send_text(block, text)?;
    let at = kitchn_core::now_utc_precise();
    rex.press_enter(block).context(NotSent::Unseen)?;
    pane.entered(&at);
    submitted(rex, block, text)?;
    Ok(Typed::Entered { at })
}

/// Looks at `block` after `text` and its Enter were typed into its prompt,
/// pressing Enter again while the prompt still holds `text`, at most
/// [`ENTERS`] in all. Codex takes text typed in one burst as a paste, and an
/// Enter that follows at once as a new line in it; a later Enter sends it.
/// Taken once the prompt is empty, or the agent shows something other than
/// a prompt.
///
/// # Errors
/// [`NotSent`] for every other end: the line is typed, so it is never typed
/// again, and it is not delivered unless it was seen taken.
fn submitted(rex: &RexCli, block: &BlockId, text: &str) -> Result<()> {
    let mut enters = 1;
    loop {
        std::thread::sleep(SETTLE);
        match showing(rex, block).context(NotSent::Unseen)? {
            Some(Showing::Draft(draft)) if holds(&draft, text) => {}
            Some(Showing::Draft(_)) => return Err(NotSent::Changed.into()),
            Some(Showing::Prompt | Showing::Dialog(_) | Showing::Unknown) => return Ok(()),
            None => return Err(NotSent::Closed.into()),
        }
        if enters >= ENTERS {
            return Err(NotSent::Held { enters }.into());
        }
        rex.press_enter(block).context(NotSent::Unseen)?;
        enters += 1;
    }
}

/// Whether `draft`, the text a prompt shows, is `text`. Whitespace is not
/// compared: a prompt wraps a line where it likes, and Codex's dropped
/// Enter adds a new line.
fn holds(draft: &str, text: &str) -> bool {
    let bare = |s: &str| s.split_whitespace().collect::<String>();
    bare(draft) == bare(text)
}

/// A line kitchn typed into an agent's prompt and did not see sent. It is
/// never typed again: it may have been sent, or still stand in the prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotSent {
    /// The prompt still holds the line after this many Enters.
    Held {
        /// The Enters pressed.
        enters: u32,
    },
    /// The prompt holds other text than the line: someone edited it, or the
    /// prompt shows only part of a long line.
    Changed,
    /// The pane closed before the line was seen taken.
    Closed,
    /// A key or a look at the pane failed after the line was typed.
    Unseen,
}

impl fmt::Display for NotSent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Held { enters } => write!(
                f,
                "typed, not sent: the agent's prompt still holds the line after {enters} Enters"
            ),
            Self::Changed => {
                f.write_str("typed, not seen sent: the agent's prompt holds other text")
            }
            Self::Closed => f.write_str("typed, not seen sent: the pane closed"),
            Self::Unseen => f.write_str("typed, not seen sent"),
        }
    }
}

impl std::error::Error for NotSent {}

/// Waits up to `patience` for `block`, just started or resumed, to show an
/// empty prompt, and to keep it for [`STEADY`]. Claude's question about how to resume is answered on the
/// way: the full session, since a summary drops what the agent knew. The
/// caller holds the pane, so no line is typed at a prompt drawn before that
/// question.
///
/// # Errors
/// When Rex cannot read the pane or refuses a key.
pub fn settle(
    _pane: &PaneLock,
    rex: &RexCli,
    block: &BlockId,
    patience: Duration,
) -> kitchn_core::Result<Look> {
    let until = Instant::now() + patience;
    let mut keys = 0;
    let mut empty_since: Option<Instant> = None;
    loop {
        if let Some(Showing::Dialog(asked @ Kind::Resume { full_selected })) = showing(rex, block)?
            && keys < RESUME_KEYS
        {
            keys += 1;
            empty_since = None;
            if full_selected {
                rex.press_enter(block)?;
            } else {
                rex.press_down(block)?;
            }
            redrawn(rex, block, &Showing::Dialog(asked))?;
            continue;
        }
        match free(rex, block, Duration::ZERO)? {
            // Seen to the end even past `patience`: at most `STEADY`.
            Look::Free => {
                if empty_since.get_or_insert_with(Instant::now).elapsed() >= STEADY {
                    return Ok(Look::Free);
                }
            }
            Look::Busy(Busy::Closed) => return Ok(Look::Busy(Busy::Closed)),
            Look::Busy(busy) => {
                empty_since = None;
                if Instant::now() >= until {
                    return Ok(Look::Busy(busy));
                }
            }
        }
        std::thread::sleep(SETTLE);
    }
}

/// Waits, at most [`REDRAW_LOOKS`] looks, for `block` to show something
/// other than `was`: a key pressed on a screen not yet redrawn would act on
/// the next one.
fn redrawn(rex: &RexCli, block: &BlockId, was: &Showing) -> kitchn_core::Result<()> {
    for _ in 0..REDRAW_LOOKS {
        std::thread::sleep(SETTLE);
        if showing(rex, block)?.as_ref() != Some(was) {
            return Ok(());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
