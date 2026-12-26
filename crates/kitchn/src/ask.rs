//! `kitchn ask` and `kitchn answer`: workers' questions go through the
//! repository's sous-chef, so the owner manages one tab per project (and the
//! board's Questions tab) instead of every worker's terminal.

use anyhow::{Context, Result, bail};
use kitchn_core::{BlockId, Home, Pick, RexCli, TaskId, TaskMeta, answer, ask};

use crate::message::Waits;
use crate::orders::{Given, Line, Turn, Weight};
use crate::pane_lock::{LineLock, PaneLock};
use crate::screen::{Busy, Typed};
use crate::steps::{self, Step};
use crate::util::now_utc;

/// The owner's name, from the settings.
pub fn owner(home: &Home) -> String {
    kitchn_core::Config::load(home).map_or_else(|_| "the owner".into(), |c| c.owner)
}

/// One line: Rex types text as keys, and a newline would send it early.
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// An order without a signature the sender added itself ("Message from the
/// sous-chef, …"): `tell` signs it once.
fn unsigned(text: &str) -> &str {
    ["Order from the sous-chef", "Message from the sous-chef"]
        .iter()
        .find_map(|sig| text.strip_prefix(sig))
        .map_or(text, |rest| rest.trim_start_matches([':', ',', '.', ' ']))
}

/// A short label for a task: `cook #100`, else its id.
pub fn label(meta: &TaskMeta) -> String {
    meta.issue
        .map_or_else(|| meta.id.to_string(), |n| format!("{} #{n}", meta.role))
}

/// Types a line into the repository's sous-chef (reopening it if closed).
fn tell_sous(meta: &TaskMeta, text: &str) -> Result<()> {
    crate::sous::tell(
        &meta.root,
        &crate::outbox::Sender::Kitchn(crate::outbox::Source::Board),
        text,
    )
    .context("the sous-chef did not get it")
}

/// The longest option label, in characters: a pick.
const MAX_LABEL: usize = 120;

/// The longest option description, in characters.
const MAX_NOTE: usize = 300;

/// The longest background (`--why`), in characters.
const MAX_WHY: usize = 2000;

/// The offered answers as `kitchn ask` takes them: each pick, with what it
/// does when the asker said.
#[derive(Debug, Default, PartialEq, Eq)]
struct Offered {
    /// The picks.
    labels: Vec<String>,
    /// What each does, in the same order.
    notes: Vec<Option<String>>,
}

/// The offered answers, each on one line, checked: at most nine, each
/// label short, and a recommendation that names one of them. An option
/// "label: what it does" is split at its first ": " into the pick and its
/// description.
fn checked_options(options: &[String], recommend: Option<u32>) -> Result<Offered> {
    let split: Vec<(String, Option<String>)> = options
        .iter()
        .map(|o| {
            let o = one_line(o);
            match o.split_once(": ") {
                Some((label, note)) if !note.trim().is_empty() => {
                    (label.trim().to_owned(), Some(note.trim().to_owned()))
                }
                Some(_) | None => (o.trim_end_matches(':').trim().to_owned(), None),
            }
        })
        .collect();
    if split.iter().any(|(label, _)| label.is_empty()) {
        bail!("an --option is empty, or has a description but no label before its \": \"");
    }
    if split.len() > 9 {
        bail!("at most 9 options (one key each); got {}", split.len());
    }
    if let Some((long, _)) = split.iter().find(|(l, _)| l.chars().count() > MAX_LABEL) {
        bail!(
            "an option's label is longer than {MAX_LABEL} characters; label it in a few words and put its effect after \": \": {long}"
        );
    }
    if let Some((label, _)) = split
        .iter()
        .find(|(_, n)| n.as_ref().is_some_and(|n| n.chars().count() > MAX_NOTE))
    {
        bail!(
            "the description of \"{label}\" is longer than {MAX_NOTE} characters; keep the background in --why"
        );
    }
    if let Some(n) = recommend {
        let count = u32::try_from(split.len()).unwrap_or(u32::MAX);
        if n == 0 || n > count {
            bail!("--recommend {n} names no option (there are {count})");
        }
    }
    let (labels, notes) = split.into_iter().unzip();
    Ok(Offered { labels, notes })
}

/// The background, trimmed, its line breaks kept; `None` when empty.
fn checked_why(why: Option<&str>) -> Result<Option<String>> {
    let Some(why) = why.map(str::trim).filter(|w| !w.is_empty()) else {
        return Ok(None);
    };
    if why.chars().count() > MAX_WHY {
        bail!("--why is longer than {MAX_WHY} characters; keep the detail in a file and name it");
    }
    Ok(Some(why.to_owned()))
}

/// "1) push it (recommended) · 2) not yet: wait for CI", for the
/// sous-chef's message.
fn options_line(q: &kitchn_core::Question) -> String {
    q.options
        .iter()
        .zip(1..)
        .map(|(o, n)| {
            let rec = if q.recommended == Some(n) {
                " (recommended)"
            } else {
                ""
            };
            match q.notes.get(&n) {
                Some(note) => format!("{n}) {o}{rec}: {note}"),
                None => format!("{n}) {o}{rec}"),
            }
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

/// What a question offers beside its text: `kitchn ask`'s flags.
#[derive(Debug, Default, clap::Args)]
pub struct Offer {
    /// The background, apart from the question: the board shows it dimmed
    /// under it.
    #[arg(long)]
    pub why: Option<String>,
    /// An answer to offer (repeat it: --option "push it" --option "not yet").
    /// The board shows them as one-key picks. "label: what it does" adds a
    /// description: the label is the pick, the rest is shown dimmed after it
    /// (split at the first ": ").
    #[arg(long = "option")]
    pub options: Vec<String>,
    /// Which option you recommend, from 1.
    #[arg(long)]
    pub recommend: Option<u32>,
    /// What a yes would do: push, pr, restart, cleanup or decision. The
    /// board shows what it touches (for push and pr: the commits and files).
    #[arg(long)]
    pub action: Option<kitchn_core::AskAction>,
    /// The task it is about, when not your own (a sous-chef asking about a cook).
    #[arg(long)]
    pub about: Option<String>,
}

pub fn run_ask(task: Option<&str>, text: &str, offer: &Offer) -> Result<()> {
    let (options, recommend) = (&offer.options, offer.recommend);
    let home = Home::from_env()?;
    let raw = task
        .map(str::to_owned)
        .or_else(|| std::env::var("KR_TASK").ok().filter(|v| !v.is_empty()))
        .context("no task: run it from a worker's tab (KR_TASK) or pass --task")?;
    let text = one_line(text);
    if text.is_empty() {
        bail!("the question is empty");
    }
    let offered = checked_options(options, recommend)?;
    let why = checked_why(offer.why.as_deref())?;
    if offer.action == Some(kitchn_core::AskAction::Post) {
        bail!("only kitchn expedite --post asks to post a review: run it for the pull request");
    }
    let subject = match &offer.about {
        Some(about) => Some(
            home.load(&TaskId::new(about)?)
                .with_context(|| format!("--about {about}: no such task"))?,
        ),
        None => home.load(&TaskId::new(&raw)?).ok(),
    };
    // A push question about an adopted pull request keeps to its rules.
    if let (Some(m), Some(action)) = (&subject, offer.action) {
        crate::adopt::push_gate(m, action)?;
    }
    // A push is asked for only when every commit it would send is by the
    // project's identity.
    if let (Some(about), Some(m)) = (&offer.about, &subject)
        && matches!(
            offer.action,
            Some(kitchn_core::AskAction::Push | kitchn_core::AskAction::Pr)
        )
        && m.role == kitchn_core::Role::Cook
    {
        crate::identity::guard_push(&home, m)
            .with_context(|| format!("not asking to push {about}"))?;
    }
    let asking = kitchn_core::Asking {
        text: &text,
        options: &offered.labels,
        recommended: recommend,
        action: offer.action,
        about: offer.about.as_deref(),
        incident: None,
        why: why.as_deref(),
        notes: &offered.notes,
    };
    if crate::sous::of_task(&home, &raw).is_some() {
        // The sous-chef asks the owner: on the board, not in its terminal.
        let q = kitchn_core::record_question(&home, &TaskId::new(&raw)?, asking, &now_utc())?;
        let to = format!("{} as Q{}, on the board's Questions tab", owner(&home), q.n);
        print!("{}", asked(&crate::human::Look::stdout(), &to));
        return Ok(());
    }
    let mut meta = home.load(&TaskId::new(&raw)?)?;
    let asker = meta.clone();
    let q = ask_worker(&home, &mut meta, asking, |q| sous_line(&home, &asker, q))?;
    let to = format!("the sous-chef as Q{}", q.n);
    print!("{}", asked(&crate::human::Look::stdout(), &to));
    Ok(())
}

/// What a worker's sous-chef reads of its question `q`.
pub fn sous_line(home: &Home, meta: &TaskMeta, q: &kitchn_core::Question) -> String {
    let id = &meta.id;
    format!(
        "kitchn question from {} ({id}), Q{}: {}{}{} | Answer it if your authority and the journal's decisions cover it, else ask {}; then reply with: kitchn answer {id} \"<answer>\"",
        label(meta),
        q.n,
        q.text,
        q.why
            .as_deref()
            .map_or_else(String::new, |w| format!(" | why: {}", one_line(w))),
        if q.options.is_empty() {
            String::new()
        } else {
            format!(" | options: {}", options_line(q))
        },
        owner(home),
    )
}

/// Records a worker's question, notes it in its feed and tells its
/// sous-chef `line(question)`. Returns the question.
///
/// # Errors
/// When the question cannot be recorded or the sous-chef cannot be told.
pub fn ask_worker(
    home: &Home,
    meta: &mut TaskMeta,
    asking: kitchn_core::Asking<'_>,
    line: impl FnOnce(&kitchn_core::Question) -> String,
) -> Result<kitchn_core::Question> {
    let q = ask(home, meta, asking, &now_utc())?;
    announce(home, meta, &q, &line(&q))?;
    Ok(q)
}

/// Makes a recorded question known: a line in the worker's feed, and
/// `line` to its sous-chef.
///
/// # Errors
/// When the sous-chef cannot be told.
pub fn announce(home: &Home, meta: &TaskMeta, q: &kitchn_core::Question, line: &str) -> Result<()> {
    crate::activity::note(
        home,
        meta,
        kitchn_core::ActivityKind::Question,
        &format!("asked Q{}: {}", q.n, q.text),
    );
    tell_sous(meta, line)
}

/// What `kitchn ask` and an approval request print.
#[must_use]
pub fn asked_line(to: &str) -> String {
    asked(&crate::human::Look::stdout(), to)
}

/// What `kitchn ask` prints: who was asked, then on a line of its own what
/// the asking agent must do.
fn asked(look: &crate::human::Look, to: &str) -> String {
    format!(
        "{}\n  stop here: the answer arrives in this terminal\n",
        look.summary(crate::human::Glyph::Asks, &format!("asked {to}"))
    )
}

/// What `kitchn answer` prints once delivered, with what became of the
/// sous-chef's copy. Its first line starts with "answered " in a pipe: the
/// board reads it so.
fn answer_said(
    look: &crate::human::Look,
    whom: &str,
    qs: &str,
    text: &str,
    told: Option<crate::sous::Delivery>,
) -> String {
    use crate::sous::Delivery;
    let told = match told {
        Some(Delivery::Told) => "\n  its sous-chef was told",
        Some(Delivery::Queued) => "\n  its sous-chef is told once it can take it",
        Some(Delivery::Off) => {
            "\n  recorded; the sous-chef is off, so it was not told (kitchn souschef on)"
        }
        None => "",
    };
    format!(
        "{}{told}\n",
        look.summary(
            crate::human::Glyph::Done,
            &format!("answered {qs} of {whom}: {text}")
        )
    )
}

/// `kitchn tell TASK TEXT`: an order typed into a worker's tab as "Order
/// from the sous-chef: …", and recorded in its feed.
///
/// # Errors
/// When the order is empty, the task has no open tab or Rex refuses.
pub fn run_tell(task: &str, text: &str) -> Result<()> {
    let home = Home::from_env()?;
    let rex = RexCli::from_env();
    let id = TaskId::new(task)?;
    // A dialog about to close, or a prompt being redrawn, is waited for
    // here, without the house lock.
    if let Some(block) = &home.load(&id)?.block {
        crate::orders::await_prompt(&rex, block)?;
    }
    let given = tell_in(&home, &rex, task, text)?;
    crate::flush::soon(&home, &id);
    println!("{}", told_line(&home, &id, &given));
    Ok(())
}

/// What `kitchn tell` prints: "told" only once the agent started a turn.
fn told_line(home: &Home, id: &TaskId, given: &Given) -> String {
    match given {
        Given::Queued(busy) => {
            format!("queued: {busy}; {id} gets it once its prompt is empty")
        }
        Given::Typed { since } => match crate::orders::turn_after(home, id, since) {
            Turn::Started => format!("told {id}"),
            Turn::NotStarted => format!(
                "typed into {id}'s tab, but no turn started: look at it (kitchn peek {id}) before telling it again"
            ),
            Turn::Unrecorded => format!(
                "typed into {id}'s tab; its agent has recorded no turn yet, so kitchn cannot say it took it (kitchn peek {id})"
            ),
        },
    }
}

/// Why `meta` takes no order, and what to run instead: a headless run reads
/// its brief once and nothing typed into its tab. None for a worker that
/// takes orders.
fn takes_no_order(meta: &TaskMeta) -> Option<String> {
    use kitchn_core::Role;
    let instead = match meta.role {
        Role::Cook | Role::Gardener | Role::Drafter => return None,
        Role::Expediter => format!(
            "once it ends, run kitchn expedite -C {} {} --again --note \"<order>\"",
            meta.root.display(),
            meta.pr
                .map_or_else(|| "<number>".to_owned(), |n| n.to_string())
        ),
        Role::Commis => "ask again with kitchn research, the order in the question".to_owned(),
        Role::Inspector => {
            "tell the worker it inspects, or inspect that one again once this ends".to_owned()
        }
    };
    Some(format!(
        "{} is a headless {} run: nothing typed into its tab reaches it, so nothing was sent; {instead}",
        meta.id,
        meta.role.as_str()
    ))
}

/// [`run_tell`] in `home`. Under the task's line lock, so neither tidy nor a
/// dishwash closes its pane under the order, and looked at under the house
/// lock, so a release under way ends first; an earlier `kitchn done` no
/// longer stands once the worker has new work.
fn tell_in(home: &Home, rex: &RexCli, task: &str, text: &str) -> Result<Given> {
    let text = unsigned(&one_line(text)).to_owned();
    if text.is_empty() {
        bail!("an empty order says nothing");
    }
    let id = TaskId::new(task)?;
    let lines = LineLock::take(home, &id)?;
    let lock = home.lock()?;
    let meta = home.load(&id)?;
    drop(lock);
    if let Some(why) = takes_no_order(&meta) {
        bail!(why);
    }
    let block = meta
        .block
        .clone()
        .with_context(|| format!("{task} has no tab"))?;
    if !rex.pane_exists(&block)? {
        bail!("{task}'s tab is closed: kitchn reopen {task}, then tell it again");
    }
    let line = Line::new(Weight::Order, format!("Order from the sous-chef: {text}"));
    let given = crate::orders::give(home, rex, &lines, &meta, line)?;
    let said = match &given {
        Given::Typed { .. } => format!("order: {text}"),
        Given::Queued(busy) => format!("order queued ({busy}): {text}"),
    };
    crate::activity::note(home, &meta, kitchn_core::ActivityKind::Event, &said);
    Ok(given)
}

/// Who `--by` names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Answerer {
    /// The sous-chef.
    SousChef,
    /// The owner.
    Owner,
}

/// Who answers a question.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnswerBy {
    /// The sous-chef, within its authority.
    SousChef,
    /// The owner, on the board or from a terminal.
    Owner,
    /// The owner, in the sous-chef's tab; the sous-chef records it.
    OwnerInChat,
}

impl AnswerBy {
    /// From `--by` and `--relayed`: `--relayed` is the owner's words, so it
    /// implies `--by owner`; with no `--by` the sous-chef answers.
    ///
    /// # Errors
    /// When `--relayed` comes with `--by sous-chef`.
    pub fn from_cli(by: Option<Answerer>, relayed: bool) -> Result<Self> {
        match (by, relayed) {
            (None | Some(Answerer::SousChef), false) => Ok(Self::SousChef),
            (Some(Answerer::Owner), false) => Ok(Self::Owner),
            (None | Some(Answerer::Owner), true) => Ok(Self::OwnerInChat),
            (Some(Answerer::SousChef), true) => {
                bail!(
                    "--relayed records the owner's words, not the sous-chef's: drop --by sous-chef"
                )
            }
        }
    }

    /// What the question record keeps as its answerer.
    #[must_use]
    pub const fn recorded(self) -> &'static str {
        match self {
            Self::SousChef => "sous-chef",
            Self::Owner | Self::OwnerInChat => "owner",
        }
    }
}

/// Whether to type the answer into the tab of the sous-chef that asked: not
/// when the sous-chef itself is answering (it knows), nor when it relays
/// the owner's words from its own tab.
fn echo_to_sous(asker: &str, by: AnswerBy, caller: Option<&str>) -> bool {
    match by {
        AnswerBy::Owner => true,
        AnswerBy::OwnerInChat => false,
        AnswerBy::SousChef => caller != Some(asker),
    }
}

/// Refuses an owner-only answer unless the owner gives it: `caller` is who
/// runs the command as [`run_answer`] found it, not what `--by` says, so a
/// worker cannot answer as the owner. The owner answers from a terminal
/// or the board; the project's own sous-chef may relay the owner's words
/// from its tab (`--relayed`), as it does for every owner answer.
fn owner_answers(home: &Home, sous: &str, caller: Option<&str>, by: AnswerBy) -> Result<()> {
    use crate::memory::Caller;
    let allowed = match (Caller::of(home, caller)?, by) {
        (Caller::Owner, AnswerBy::Owner | AnswerBy::OwnerInChat) => true,
        (Caller::SousChef { project }, AnswerBy::OwnerInChat) => project == sous,
        (Caller::Owner | Caller::SousChef { .. }, AnswerBy::SousChef | AnswerBy::Owner)
        | (Caller::Worker(_), AnswerBy::SousChef | AnswerBy::Owner | AnswerBy::OwnerInChat) => {
            false
        }
    };
    if !allowed {
        bail!("kitchn answer --by owner, from the owner's terminal or the board");
    }
    Ok(())
}

/// Refuses an answer to a question that asks for an outward write
/// ([`crate::approval::exact`]) unless the owner gives it, or the project's
/// own sous-chef relays it: read under the house lock (`held`) that takes it.
fn owner_approves(
    home: &Home,
    held: &kitchn_core::HouseLock,
    sous: &str,
    only: Option<u32>,
    caller: Option<&str>,
    by: AnswerBy,
) -> Result<()> {
    let writes = crate::approval::exact::Approvals::of(home, sous)?;
    let Some(a) = writes.guarded(held, only)? else {
        return Ok(());
    };
    if by == AnswerBy::OwnerInChat && !a.change.effect.relayed() {
        bail!(
            "{} is never relayed: {} answers Q{} on the board or in their own terminal",
            a.change.effect.named(),
            owner(home),
            a.question
        );
    }
    owner_answers(home, sous, caller, by).with_context(|| {
        format!(
            "only the owner answers Q{}, the approval of {}",
            a.question,
            a.change.effect.named()
        )
    })
}

/// What an answer to `meta`'s questions claims, decided under the held
/// house lock (`_held`), where approval requests are registered too. An
/// open approval request (see [`crate::approval`]) is claimed only by an
/// answer that names its number, and only from the owner or the worker's
/// own sous-chef relaying the owner's words; an unnumbered answer never
/// touches it. An unnumbered answer takes the one open question and is
/// refused while several are open: it was written for one of them.
fn pick_under_lock(
    home: &Home,
    _held: &kitchn_core::HouseLock,
    meta: &TaskMeta,
    only: Option<u32>,
    caller: Option<&str>,
    by: AnswerBy,
) -> Result<Pick> {
    // Unreadable, it may be an approval: nothing is taken.
    let gate = crate::approval::open_question(home, &meta.id).with_context(|| {
        format!(
            "cannot tell whether {}'s questions include an approval; nothing answered",
            meta.id
        )
    })?;
    match (only, gate) {
        (Some(n), Some(g)) if n == g => {
            let project = crate::workspace::project_of(home, &meta.root);
            owner_answers(home, &project, caller, by).with_context(|| {
                format!(
                    "only the owner answers Q{n}, the approval of {}'s outward steps",
                    meta.id
                )
            })?;
            Ok(Pick::One(n))
        }
        (Some(n), _) => Ok(Pick::One(n)),
        (None, Some(g)) => {
            let others = kitchn_core::questions(home, &meta.id)
                .iter()
                .any(|q| q.is_open() && q.n != g);
            if !others {
                bail!(
                    "Q{g} is the approval of {}'s outward steps: only the owner answers it, naming it (--q {g})",
                    meta.id
                );
            }
            Ok(Pick::Sole { except: Some(g) })
        }
        (None, None) => Ok(Pick::Sole { except: None }),
    }
}

/// `kitchn answer`: records the answer, then types it into the asker's tab.
/// `--by owner` (the board) also tells the sous-chef, so its journal keeps up.
/// An answer given as the owner's is first traced to who runs the command
/// ([`crate::caller::my_seat`]) and noted in the asker's [`GIVEN`].
/// Nobody has to read what it prints: once claimed, the answer is delivered
/// or acted on and the sous-chef told, also when the board that ran it quit.
///
/// # Errors
/// When kitchn cannot tell who answers, may not take the answer from them,
/// or cannot record or deliver it.
pub fn run_answer(id: &str, only: Option<u32>, text: &str, by: AnswerBy) -> Result<()> {
    crate::pipe::outlive_reader();
    steps::answering(id, only);
    let answered = answer_steps(id, only, text, by);
    steps::exit(answered.is_ok());
    answered
}

/// [`run_answer`] after its start is noted.
fn answer_steps(id: &str, only: Option<u32>, text: &str, by: AnswerBy) -> Result<()> {
    let home = Home::from_env()?;
    let rex = RexCli::from_env();
    let caller = match by {
        AnswerBy::SousChef => std::env::var("KR_TASK").ok(),
        AnswerBy::Owner | AnswerBy::OwnerInChat => {
            let seat = steps::timed(Step::Seat, || crate::caller::my_seat(&home, &rex))?;
            let on_board = std::env::var_os(ON_BOARD).is_some();
            note_given(
                &home,
                &TaskId::new(id)?,
                &GivenAnswer::new(only, text, by, &seat, on_board),
            )?;
            seat.task()
        }
    };
    let answered = answer_in(&home, &rex, id, only, text, by, caller.as_deref());
    // One left waiting goes in at the asker's next empty prompt, also when
    // kitchn could not finish what the answer asked for.
    crate::flush::soon(&home, &TaskId::new(id)?);
    answered
}

/// The file beside a task's questions that keeps how each answer given as
/// the owner's reached kitchn, refused ones included.
const GIVEN: &str = "answers.jsonl";

/// Set by a board for the `kitchn answer` it runs. It is only noted in
/// [`GIVEN`] and grants nothing.
pub const ON_BOARD: &str = "KITCHN_ON_BOARD";

/// How an answer given as the owner's reached kitchn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
enum Channel {
    /// A board's confirm box.
    Board,
    /// `kitchn answer --by owner`, typed or run elsewhere.
    Command,
    /// The sous-chef, passing on the owner's words.
    Relayed,
}

/// One line of [`GIVEN`].
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct GivenAnswer<'a> {
    at: String,
    /// The question it named, if it named one.
    #[serde(skip_serializing_if = "Option::is_none")]
    q: Option<u32>,
    channel: Channel,
    /// Whose pane it came from, as `KR_TASK` names it; absent from the
    /// owner's own terminal.
    #[serde(skip_serializing_if = "Option::is_none")]
    from: Option<String>,
    /// The Rex pane it says it ran in.
    #[serde(skip_serializing_if = "Option::is_none")]
    pane: Option<String>,
    pid: u32,
    answer: &'a str,
}

impl<'a> GivenAnswer<'a> {
    fn new(
        q: Option<u32>,
        answer: &'a str,
        by: AnswerBy,
        seat: &crate::caller::Seat,
        on_board: bool,
    ) -> Self {
        use crate::caller::Seat;
        let channel = match (by, seat) {
            (AnswerBy::OwnerInChat, _) => Channel::Relayed,
            (AnswerBy::Owner | AnswerBy::SousChef, Seat::Board(_)) => Channel::Board,
            (AnswerBy::Owner | AnswerBy::SousChef, Seat::Owner) if on_board => Channel::Board,
            (
                AnswerBy::Owner | AnswerBy::SousChef,
                Seat::Owner | Seat::Sous(_) | Seat::Worker(_),
            ) => Channel::Command,
        };
        Self {
            at: kitchn_core::now_utc_precise(),
            q,
            channel,
            from: seat.task(),
            pane: crate::board_keep::own_block().map(|b| b.as_str().to_owned()),
            pid: std::process::id(),
            answer,
        }
    }
}

/// Notes `given` beside `task`'s questions, before anything acts on it. A
/// task that asked nothing has no such folder and nothing to answer.
fn note_given(home: &Home, task: &TaskId, given: &GivenAnswer<'_>) -> Result<()> {
    let dir = home.task_dir(task);
    if !dir.is_dir() {
        return Ok(());
    }
    let path = dir.join(GIVEN);
    let line = serde_json::to_string(given)?;
    kitchn_core::private::append_line(&path, &kitchn_core::redact(&line))
        .with_context(|| format!("noting the answer in {}; nothing answered", path.display()))
}

/// How a line about an answer not typed yet starts, before why: printed by
/// `kitchn answer`, read and shown by the board.
pub const WAITING: &str = "waiting to deliver";

/// "waiting to deliver: the pane shows a dialog".
#[must_use]
pub fn waiting_line(waits: Waits) -> String {
    format!("{WAITING}: {waits}")
}

/// How the sous-chef gets an answer.
enum Echo {
    /// Typed into its agent, in this pane, now.
    Typed(BlockId),
    /// Kept in its outbox, typed once its agent is identified and its
    /// prompt empty; why it could not be typed at once, when tried.
    Queued(Option<Busy>),
}

impl Echo {
    /// Its [`waiting_line`], when it is not typed yet.
    fn waits(self) -> Option<String> {
        match self {
            Self::Queued(busy) => Some(waiting_line(busy.into())),
            Self::Typed(_) => None,
        }
    }
}

/// Answers are typed only into a sous-chef agent identified in `block`: a
/// restored shell would run the answer as a command. A program not
/// identified (yet) gets it through the outbox, which types it once it is.
fn sous_echo(home: &Home, rex: &RexCli, name: &str, block: BlockId) -> Result<Echo> {
    use crate::board_keep::Running;
    match steps::timed(Step::Pane, || {
        crate::board_keep::agent(rex, home, name, Some(&block))
    }) {
        Running::Ours => Ok(Echo::Typed(block)),
        Running::Unidentified | Running::Unknown => Ok(Echo::Queued(None)),
        Running::Missing => {
            bail!("the sous-chef's tab is closed: kitchn souschef, then answer again")
        }
        running @ Running::Idle { .. } => bail!(
            "the sous-chef's pane shows {running}, not its agent: kitchn souschef, then answer again"
        ),
    }
}

/// Gives the sous-chef `name` its copy of an answer as `echo` says, or
/// through its outbox when its pane cannot take it; how it went.
fn give_echo(
    home: &Home,
    rex: &RexCli,
    name: &str,
    (task, answered): (&TaskId, &[u32]),
    line: &str,
    echo: Option<Echo>,
) -> Result<Option<Echo>> {
    let busy = match echo {
        None => return Ok(None),
        Some(Echo::Typed(block)) => {
            match steps::timed(Step::Type, || {
                crate::screen::type_line(home, rex, &block, line)
            })
            .with_context(|| undelivered(&numbered(answered), "the sous-chef's tab"))?
            {
                Typed::Entered { .. } => return Ok(Some(Echo::Typed(block))),
                Typed::Busy(busy) => Some(busy),
            }
        }
        Some(Echo::Queued(busy)) => busy,
    };
    // Handed to the outbox, it is delivered once: the answer counts as
    // delivered, so answering again cannot queue it twice, and a retry after
    // a stop here replaces the line under its key.
    steps::timed(Step::Type, || {
        queue_echo(home, name, (task, answered), line, busy)
    })?;
    Ok(Some(Echo::Queued(busy)))
}

/// Keeps an answer for the sous-chef `name` in its outbox.
fn queue_echo(
    home: &Home,
    name: &str,
    (task, answered): (&TaskId, &[u32]),
    line: &str,
    busy: Option<Busy>,
) -> Result<()> {
    crate::outbox::queue_busy(
        home,
        &crate::sous::Sous::new(home, name),
        &crate::outbox::Key::answer(task, answered)?,
        &crate::outbox::Sender::Kitchn(crate::outbox::Source::Board),
        line,
        busy,
    )
    .with_context(|| {
        format!(
            "{} was not queued for the sous-chef; answer again",
            numbered(answered)
        )
    })
}

/// An answer to `asked.task`'s questions, as [`answer_in`] took it.
struct Asked<'a> {
    task: &'a TaskId,
    only: Option<u32>,
    text: &'a str,
    by: AnswerBy,
    caller: Option<&'a str>,
}

/// [`answer_in`] for a question of the sous-chef `sous`, answered by
/// `who`: kitchn's own questions are acted on; any other is claimed, its
/// copy typed into the sous-chef's tab or queued, and marked delivered, in
/// one hold of the asker's [`LineLock`]; the house lock is let go while it
/// is typed.
fn answer_sous(
    home: &Home,
    rex: &RexCli,
    sous: &crate::sous::SousMeta,
    asked: &Asked<'_>,
    who: &str,
) -> Result<()> {
    let Asked {
        task,
        only,
        text,
        by,
        caller,
    } = *asked;
    if answer_kitchn_asked(home, rex, sous, only, text, by, caller)? {
        return Ok(());
    }
    let echo = if echo_to_sous(task.as_str(), by, caller) {
        let block = sous.block.clone().context("the sous-chef has no tab")?;
        Some(sous_echo(home, rex, &sous.name, block)?)
    } else {
        None
    };
    let _lines = steps::timed(Step::LineLock, || LineLock::take(home, task))?;
    let held = steps::timed(Step::HouseLock, || home.lock())?;
    steps::timed(Step::Check, || {
        owner_approves(home, &held, &sous.name, only, caller, by)
    })?;
    let pick = crate::keepalive::pick_others(home, &sous.name, only);
    let answered = steps::timed(Step::Record, || {
        kitchn_core::claim_answer(home, &held, task, pick, text, by.recorded(), &now_utc())
    })?;
    drop(held);
    steps::resolved(task.as_str(), &answered);
    let qs = numbered(&answered);
    say_recorded(home, task, &answered);
    let line = format!("Answer from {who} ({qs}): {text}");
    let echo = give_echo(home, rex, &sous.name, (task, &answered), &line, echo)?;
    mark_delivered(home, task, &answered)?;
    say_sous_answered(&qs, text, echo.and_then(Echo::waits).as_deref());
    Ok(())
}

/// Marks the answers to `task`'s questions `ns`, typed or queued, delivered.
fn mark_delivered(home: &Home, task: &TaskId, ns: &[u32]) -> Result<()> {
    let held = steps::timed(Step::HouseLock, || home.lock())?;
    steps::timed(Step::Record, || {
        kitchn_core::answer_delivered(home, &held, task, ns)
    })?;
    Ok(())
}

/// [`run_answer`] in `home`, for `caller` (`KR_TASK`). A question whose
/// answer was delivered is refused first, with its answer, and nothing is
/// typed. Otherwise the answer is claimed (marked as being delivered),
/// typed, and marked delivered, all in one hold of the asker's [`LineLock`]:
/// of two answers to one question exactly one is delivered, and a delivery
/// that failed is delivered by the next try. The house lock is held only to
/// claim it and to mark it.
fn answer_in(
    home: &Home,
    rex: &RexCli,
    id: &str,
    only: Option<u32>,
    text: &str,
    by: AnswerBy,
    caller: Option<&str>,
) -> Result<()> {
    let text = one_line(text);
    if text.is_empty() {
        bail!("the answer is empty");
    }
    let task = TaskId::new(id)?;
    steps::timed(Step::Check, || {
        match by {
            // Who may relay comes before anything about the question.
            AnswerBy::OwnerInChat => relay_from(home, &task, caller)?,
            AnswerBy::Owner => not_a_worker(home, caller)?,
            AnswerBy::SousChef => {}
        }
        if let Some(n) = only {
            kitchn_core::not_answered(home, &task, n)?;
        }
        anyhow::Ok(())
    })?;
    let who = match by {
        AnswerBy::Owner => owner(home),
        AnswerBy::OwnerInChat => format!("{} (in the sous-chef's tab)", owner(home)),
        AnswerBy::SousChef => "the sous-chef".to_owned(),
    };
    if let Some(sous) = crate::sous::of_task(home, id) {
        let asked = Asked {
            task: &task,
            only,
            text: &text,
            by,
            caller,
        };
        return answer_sous(home, rex, &sous, &asked, &who);
    }
    let meta = home.load(&task)?;
    let block = meta.block.clone().context("the task has no tab")?;
    if !steps::timed(Step::Pane, || rex.pane_exists(&block))? {
        bail!("{id}'s tab is closed: kitchn reopen {id}, then answer again");
    }
    let in_dialog = steps::timed(Step::Pane, || {
        dialog_question(home, &meta, only, caller, by)
    })?;
    let only = in_dialog.or(only);
    if in_dialog.is_none() {
        steps::timed(Step::Prompt, || crate::orders::await_prompt(rex, &block))?;
    }
    let lines = steps::timed(Step::LineLock, || LineLock::take(home, &task))?;
    // The dialog stays as read until its keys are pressed.
    let pane = in_dialog
        .map(|_| {
            steps::timed(Step::PaneLock, || PaneLock::take(home, &block))?.with_context(|| {
                format!("another kitchn is typing into {id}'s tab: answer again in a moment")
            })
        })
        .transpose()?;
    let held = steps::timed(Step::HouseLock, || home.lock())?;
    let mut meta = still_in(home, &task, &block)?;
    let pick = steps::timed(Step::Check, || {
        pick_under_lock(home, &held, &meta, only, caller, by)
    })?;
    // Read, and refused, before anything is recorded.
    let plan = in_dialog
        .map(|q| crate::dialog::keys_for(home, rex, (&lines, &held), &meta, q, &text))
        .transpose()?;
    let answered = steps::timed(Step::Record, || {
        answer(
            home,
            &held,
            &mut meta,
            pick,
            &text,
            by.recorded(),
            &now_utc(),
        )
    })?;
    drop(held);
    steps::resolved(task.as_str(), &answered);
    let qs = numbered(&answered);
    say_recorded(home, &task, &answered);
    let heading = format!("Answer from {who} ({qs})");
    let mut given = None;
    let order = steps::timed(Step::Type, || {
        if let Some((plan, asked)) = &plan {
            crate::dialog::deliver(rex, meta.agent, &block, plan, asked)
        } else {
            let line = Line {
                answers: answered.first().copied(),
                ..Line::new(Weight::News, format!("{heading}: {text}"))
            };
            crate::orders::give(home, rex, &lines, &meta, line).map(|g| {
                given = Some(g);
                None
            })
        }
    })
    .with_context(|| undelivered(&qs, &format!("{id}'s tab")))?;
    drop(pane);
    mark_delivered(home, &task, &answered)?;
    drop(lines);
    // The order follows its option once the dialog has closed: waited for
    // without a lock, and never typed into another dialog.
    if let (Some(order), Some((_, asked))) = (order, &plan) {
        order_after(home, rex, &block, &task, asked, &order, &heading);
    }
    let landing = given.and_then(|g| landing(home, &task, &g));
    say_answered(home, &meta, (&who, by), &qs, &text, landing.as_deref());
    Ok(())
}

/// `task` as it is now, refused when its tab is no longer `block`: it may
/// have closed or changed while the locks were awaited.
fn still_in(home: &Home, task: &TaskId, block: &BlockId) -> Result<TaskMeta> {
    let meta = home.load(task)?;
    if meta.block.as_ref() != Some(block) || meta.extra_str("closed_at").is_some() {
        bail!("{task}'s tab closed or changed meanwhile: answer again");
    }
    Ok(meta)
}

/// The question an answer to `meta`'s questions gives in its agent's own
/// dialog, if any ([`crate::dialog::answering`]): a permission prompt
/// only from the owner, as an approval.
fn dialog_question(
    home: &Home,
    meta: &TaskMeta,
    only: Option<u32>,
    caller: Option<&str>,
    by: AnswerBy,
) -> Result<Option<u32>> {
    let in_dialog = crate::dialog::answering(home, meta, only)?;
    if let Some((n, crate::dialog::Prompt::Permission)) = in_dialog {
        let project = crate::workspace::project_of(home, &meta.root);
        owner_answers(home, &project, caller, by).with_context(|| {
            format!(
                "only the owner answers Q{n}, {}'s permission prompt; nothing typed",
                meta.id
            )
        })?;
    }
    Ok(in_dialog.map(|(n, _)| n))
}

/// What an answer's reader must know when its agent has not taken it yet.
fn landing(home: &Home, id: &TaskId, given: &Given) -> Option<String> {
    match given {
        Given::Queued(busy) => Some(waiting_line(Waits::Busy(*busy))),
        Given::Typed { since } => match crate::orders::turn_after(home, id, since) {
            Turn::Started | Turn::Unrecorded => None,
            Turn::NotStarted => Some(format!(
                "typed, but no turn started: look at it (kitchn peek {id})"
            )),
        },
    }
}

/// A worker's answered questions in its feed, told to its sous-chef when
/// the owner answered, and said.
fn say_answered(
    home: &Home,
    meta: &TaskMeta,
    (who, by): (&str, AnswerBy),
    qs: &str,
    text: &str,
    landing: Option<&str>,
) {
    crate::activity::note(
        home,
        meta,
        kitchn_core::ActivityKind::Question,
        &format!("{who} answered {qs}: {text}"),
    );
    let told = if by == AnswerBy::Owner {
        told_sous(home, meta, qs, text)
    } else {
        None
    };
    let whom = crate::human::id_named(meta);
    print!(
        "{}",
        answer_said(&crate::human::Look::stdout(), &whom, qs, text, told)
    );
    if let Some(landing) = landing {
        println!("  {landing}");
    }
}

/// Types `order` once `asked`, the dialog just answered, has closed. When
/// it does not close, or another question takes its place, the order is
/// not typed: that question is filed in turn, and the answerer is told to
/// send the order later. The answer was delivered either way.
fn order_after(
    home: &Home,
    rex: &RexCli,
    block: &kitchn_core::BlockId,
    task: &TaskId,
    asked: &crate::dialog::Dialog,
    order: &str,
    heading: &str,
) {
    let later = format!("send it with kitchn tell {task} once its dialog is answered");
    match crate::dialog::closed(rex, block, asked) {
        Ok(crate::dialog::Closing::Closed) => {
            let line = Line::new(Weight::News, format!("{heading}: {order}"));
            let given = LineLock::take(home, task).and_then(|lines| {
                let meta = home.load(task)?;
                crate::orders::give(home, rex, &lines, &meta, line)
            });
            match given {
                Ok(given) => {
                    if let Some(landing) = landing(home, task, &given) {
                        eprintln!("kitchn: the order after the answer: {landing}");
                    }
                }
                Err(e) => eprintln!("kitchn: the order was not typed ({e:#}); {later}"),
            }
        }
        Ok(crate::dialog::Closing::Open) => {
            eprintln!("kitchn: the order was not typed: the dialog did not close; {later}");
        }
        Ok(crate::dialog::Closing::Replaced(next)) => {
            match crate::dialog::file_next(home, rex, task, &next) {
                Ok(Some(n)) => eprintln!(
                    "kitchn: the order was not typed: the dialog asked another question, filed as Q{n}; {later}"
                ),
                Ok(None) => eprintln!(
                    "kitchn: the order was not typed: the dialog asked another question; {later}"
                ),
                Err(e) => eprintln!(
                    "kitchn: the order was not typed: the dialog asked another question, which could not be filed ({e:#}); {later}"
                ),
            }
        }
        Err(e) => eprintln!("kitchn: the order was not typed ({e:#}); {later}"),
    }
}

/// The sous-chef's questions kitchn asked itself and acts on when the
/// owner answers: the keeps-closing notice, and a stuck task's question
/// ([`crate::incident`]), whose answer recovers, parks or closes the task.
/// True when the answer was to one; an unnumbered answer while stuck
/// questions are open is refused, so free text never settles them.
fn answer_kitchn_asked(
    home: &Home,
    rex: &RexCli,
    sous_meta: &crate::sous::SousMeta,
    only: Option<u32>,
    text: &str,
    by: AnswerBy,
    caller: Option<&str>,
) -> Result<bool> {
    let sous = sous_meta.name.as_str();
    // The keeps-closing notice: the owner's answer reopens it or turns it off.
    if let Some(n) = crate::keepalive::notice_answered(home, sous, only) {
        resolved_sous(sous, n);
        owner_answers(home, sous, caller, by)
            .with_context(|| format!("only the owner answers Q{n}, the keeps-closing notice"))?;
        steps::timed(Step::Act, || {
            crate::keepalive::answer_notice(home, sous, &sous_meta.root, n, text, by.recorded())
        })?;
        return Ok(true);
    }
    // The checkout's fast-forward: only the owner's answer runs it.
    if let Some(n) = crate::sync::answered(home, sous, only) {
        resolved_sous(sous, n);
        owner_answers(home, sous, caller, by)
            .with_context(|| format!("only the owner answers Q{n}, the checkout's fast-forward"))?;
        let done = steps::timed(Step::Act, || {
            crate::sync::answer(home, sous, &sous_meta.root, n, text, by.recorded())
        });
        return acted(home, rex, sous, n, by, done.map(|()| ACTED.to_owned()));
    }
    // A fresh conversation: the owner's answer refreshes it or keeps it.
    if let Some(n) = crate::refresh::answered(home, sous, only) {
        resolved_sous(sous, n);
        owner_answers(home, sous, caller, by).with_context(|| {
            format!("only the owner answers Q{n}, the refresh of its conversation")
        })?;
        steps::timed(Step::Act, || {
            crate::refresh::answer(home, rex, sous_meta, n, text, by.recorded(), caller)
        })?;
        return Ok(true);
    }
    if let Some((n, about)) = crate::incident::answered(home, sous, only) {
        resolved_sous(sous, n);
        owner_answers(home, sous, caller, by)
            .with_context(|| format!("only the owner answers Q{n}, about {about} being stuck"))?;
        let done = steps::timed(Step::Act, || {
            crate::incident::answer(home, rex, sous, n, text, by.recorded())
        });
        return acted(home, rex, sous, n, by, done.map(|_| ACTED.to_owned()));
    }
    if let Some(n) = crate::disk::release_answered(home, sous, only) {
        resolved_sous(sous, n);
        owner_answers(home, sous, caller, by)
            .with_context(|| format!("only the owner answers Q{n}, which cooks to release"))?;
        let done = steps::timed(Step::Act, || {
            crate::disk::answer_release(home, sous, n, text, by.recorded())
        });
        return acted(home, rex, sous, n, by, done.map(|()| ACTED.to_owned()));
    }
    if let Some((n, about)) = crate::desk::answered(home, sous, only) {
        resolved_sous(sous, n);
        owner_answers(home, sous, caller, by)
            .with_context(|| format!("only the owner answers Q{n}, about the review {about}"))?;
        let done = steps::timed(Step::Act, || {
            crate::desk::answer(home, rex, sous, n, text, by)
        });
        if let Ok(said) = &done {
            say_sous_answered(&format!("Q{n}"), text, None);
            println!("{said}");
        }
        return acted(home, rex, sous, n, by, done);
    }
    if only.is_none()
        && let Some(n) = crate::refresh::open_request(home, sous)
    {
        bail!(
            "name the question with --q: Q{n} asks to refresh the sous-chef's conversation and takes {} or {}",
            crate::refresh::REFRESH,
            crate::refresh::KEEP
        );
    }
    if only.is_none() {
        let desk = crate::desk::open_questions(home, sous);
        if !desk.is_empty() {
            bail!(
                "name the question with --q: {} ask about reviews and take one of their options",
                numbered(&desk)
            );
        }
        if let Some(n) = crate::disk::open_release(home, sous) {
            bail!("name the question with --q: Q{n} asks which finished cooks to release");
        }
        if let Some(n) = crate::sync::is_open(home, sous) {
            bail!(
                "name the question with --q: Q{n} asks about fast-forwarding the checkout and takes \"{}\" or \"{}\"",
                crate::sync::FAST_FORWARD,
                crate::sync::NOT_NOW
            );
        }
        let stuck = crate::incident::open_stuck_questions(home, sous);
        if !stuck.is_empty() {
            bail!(
                "name the question with --q: {} ask about stuck tasks and take recover, park or close",
                numbered(&stuck)
            );
        }
    }
    Ok(false)
}

/// Names question `n` of the sous-chef `sous` in the answer's steps.
fn resolved_sous(sous: &str, n: u32) {
    if let Ok(task) = crate::sous::task_id(sous) {
        steps::resolved(task.as_str(), &[n]);
    }
}

/// Refuses `--by owner` from a worker, whatever the question.
fn not_a_worker(home: &Home, caller: Option<&str>) -> Result<()> {
    use crate::memory::Caller;
    match Caller::of(home, caller)? {
        Caller::Owner | Caller::SousChef { .. } => Ok(()),
        Caller::Worker(m) => bail!(
            "{} is a worker: only the owner answers --by owner, from their terminal or the board; nothing answered",
            m.id
        ),
    }
}

/// Refuses a relayed answer to `task`'s questions unless the sous-chef of
/// their project gives it: the caller is read from `KR_TASK`, so neither a
/// worker, another project's sous-chef nor a terminal relays the owner's
/// words.
fn relay_from(home: &Home, task: &TaskId, caller: Option<&str>) -> Result<()> {
    use crate::memory::Caller;
    let project = match crate::sous::of_task(home, task.as_str()) {
        Some(sous) => sous.name,
        None => crate::workspace::project_of(home, &home.load(task)?.root),
    };
    match Caller::of(home, caller)? {
        Caller::SousChef { project: p } if p == project => Ok(()),
        Caller::Owner | Caller::SousChef { .. } | Caller::Worker(_) => bail!(
            "only {project}'s sous-chef relays the owner's answer; the owner answers with --by owner"
        ),
    }
}

/// What the sous-chef is told of an action that says no more of itself.
const ACTED: &str = "kitchn acted on it";

/// Passes on `done`, what kitchn's own action on the answer to the
/// sous-chef `name`'s question `n` came to, once the sous-chef that asked
/// has been told of it: it waits for its answer whoever acts on it. A
/// question the failure left open was not answered, so nothing is said.
/// The action stands either way: a failure to tell is a warning, kept in the
/// sous-chef's feed.
fn acted(
    home: &Home,
    rex: &RexCli,
    name: &str,
    n: u32,
    by: AnswerBy,
    done: Result<String>,
) -> Result<bool> {
    match by {
        AnswerBy::Owner => match steps::timed(Step::Type, || tell_acted(home, rex, name, n, &done))
        {
            Ok(Some(waits)) => println!("  {waits}"),
            Ok(None) => {}
            Err(e) => {
                let why = crate::human::short(&e);
                eprintln!("warning: the sous-chef did not get it: {why}");
                // Kept where it lasts: nobody may read this command.
                crate::keepalive::note(
                    home,
                    name,
                    kitchn_core::ActivityKind::Guard,
                    &untold(&format!("Q{n}"), &why),
                );
            }
        },
        // It gave the answer itself, and reads this command's output.
        AnswerBy::OwnerInChat | AnswerBy::SousChef => {}
    }
    done.map(|_| true)
}

/// Tells the sous-chef `name` how its question `n` was answered, and what
/// kitchn's action on it came to (`done`); its [`waiting_line`] when that waits.
fn tell_acted(
    home: &Home,
    rex: &RexCli,
    name: &str,
    n: u32,
    done: &Result<String>,
) -> Result<Option<String>> {
    let sous = crate::sous::Sous::new(home, name);
    let task = crate::sous::task_id(name)?;
    let answer = kitchn_core::questions_checked(home, &task)?
        .into_iter()
        .find(|q| q.n == n && !q.is_open())
        .and_then(|q| q.answer);
    let Some(answer) = answer.filter(|_| !sous.is_off()) else {
        return Ok(None);
    };
    let outcome = match done {
        Ok(said) => said.clone(),
        Err(e) => format!("kitchn could not finish it: {}", crate::human::short(e)),
    };
    let line = one_line(&format!(
        "Answer from {} (Q{n}): {answer} | {outcome}",
        owner(home)
    ));
    let key = crate::outbox::Key::answer(&task, &[n])?;
    let from = crate::outbox::Sender::Kitchn(crate::outbox::Source::Board);
    let told = crate::outbox::tell_sous(home, rex, &sous, &key, &from, &line)?;
    if told.reached() {
        return Ok(None);
    }
    Ok(crate::outbox::waits_for(&sous, &key)?.map(waiting_line))
}

/// Tells the sous-chef the owner's answer to a worker (relayed answers
/// come from the sous-chef's tab, so it knows already) and says what became
/// of it. The answer is delivered either way: a failure is a warning, kept
/// in the worker's feed, as nobody may read this command.
fn told_sous(home: &Home, meta: &TaskMeta, qs: &str, text: &str) -> Option<crate::sous::Delivery> {
    let line = format!(
        "kitchn: {} answered {} ({}) {qs}: {text}",
        owner(home),
        label(meta),
        meta.id,
    );
    match crate::sous::tell_how(&meta.root, &crate::outbox::Sender::Owner, &line)
        .context("the sous-chef did not get it")
    {
        Ok(how) => Some(how),
        Err(e) => {
            let why = crate::human::short(&e);
            eprintln!("warning: {why}");
            crate::activity::note(
                home,
                meta,
                kitchn_core::ActivityKind::Guard,
                &untold(qs, &why),
            );
            None
        }
    }
}

/// What a feed keeps when the sous-chef was not told of the owner's answer
/// to `qs`, and `why`.
fn untold(qs: &str, why: &str) -> String {
    format!("the sous-chef was not told of the answer to {qs}: {why}")
}

/// "Q3, Q4".
/// Says what became of an answer to the sous-chef's own question: `waits`,
/// its [`waiting_line`], when it is not typed yet.
fn say_sous_answered(qs: &str, text: &str, waits: Option<&str>) {
    let look = crate::human::Look::stdout();
    print!("{}", answer_said(&look, "the sous-chef", qs, text, None));
    if let Some(waits) = waits {
        println!("  {waits}");
    }
}

/// Says which question an answer was recorded for, before it is typed:
/// whatever happens to the typing, the answerer knows what it settled.
fn say_recorded(home: &Home, task: &TaskId, answered: &[u32]) {
    for q in kitchn_core::questions(home, task)
        .iter()
        .filter(|q| answered.contains(&q.n))
    {
        println!("recorded as Q{} of {task}: {}", q.n, q.first_line());
    }
}

fn numbered(ns: &[u32]) -> String {
    ns.iter()
        .map(|n| format!("Q{n}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// An answer claimed but not typed: it stays open, and the next try
/// delivers it.
fn undelivered(qs: &str, tab: &str) -> String {
    format!("{qs} was not delivered: typing it into {tab} failed; answer again to retry")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_owner_or_its_relaying_sous_chef_answers_an_owner_only_choice() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        crate::sous::Sous::new(&home, "eu")
            .save(&crate::sous::SousMeta {
                name: "eu".into(),
                root: "/r/eu".into(),
                ..crate::sous::SousMeta::default()
            })
            .unwrap_or_else(|e| unreachable!("{e}"));
        let worker = marked_cook(&home);
        let worker = Some(worker.id.as_str());
        let ok = |caller, by| owner_answers(&home, "eu", caller, by).is_ok();
        // A worker, whatever --by it passes.
        assert!(!ok(worker, AnswerBy::Owner), "a worker passing --by owner");
        assert!(!ok(worker, AnswerBy::OwnerInChat));
        assert!(!ok(worker, AnswerBy::SousChef));
        // The owner's terminal or board.
        assert!(ok(None, AnswerBy::Owner));
        assert!(ok(Some("eu-board"), AnswerBy::Owner));
        assert!(!ok(None, AnswerBy::SousChef));
        // The sous-chef relays the owner's words; it never answers as owner.
        assert!(ok(Some("eu-sous"), AnswerBy::OwnerInChat));
        assert!(!ok(Some("eu-sous"), AnswerBy::Owner));
        assert!(!ok(Some("eu-sous"), AnswerBy::SousChef));
        // A KR_TASK kitchn does not know is no one's authority.
        assert!(!ok(Some("nobody-i1"), AnswerBy::Owner));
    }

    fn marked_cook(home: &Home) -> TaskMeta {
        let meta: TaskMeta = serde_json::from_value(serde_json::json!({
            "id": "r-c1", "role": "cook", "repo": "acme/app", "root": "/r",
            "agent": "claude", "block": "block:1",
            "done": {"at": "2026-12-18T00:00:00Z", "why": "finished"}
        }))
        .unwrap_or_else(|e| unreachable!("{e}"));
        home.save(&meta).unwrap_or_else(|e| unreachable!("{e}"));
        meta
    }

    /// A house with the `eu` sous-chef in `block:9` holding Q1 and Q2, its
    /// agent recorded as pid 5 there, and a fake `rex` where every pane is
    /// there and runs pid 5.
    fn sous_with_questions(dir: &std::path::Path) -> (Home, RexCli, TaskId) {
        let home = Home::new(dir.join("home"));
        crate::sous::Sous::new(&home, "eu")
            .save(&crate::sous::SousMeta {
                name: "eu".into(),
                root: "/r/eu".into(),
                block: kitchn_core::BlockId::new("block:9").ok(),
                ..crate::sous::SousMeta::default()
            })
            .unwrap_or_else(|e| unreachable!("{e}"));
        let id = TaskId::new("eu-sous").unwrap_or_else(|e| unreachable!("{e}"));
        let options = [
            "yes, after the switch-over".to_owned(),
            "not now".to_owned(),
        ];
        for text in ["Make it part of kitchn?", "Which base?"] {
            let asking = kitchn_core::Asking {
                options: &options,
                ..kitchn_core::Asking::text(text)
            };
            kitchn_core::record_question(&home, &id, asking, "t1")
                .unwrap_or_else(|e| unreachable!("{e}"));
        }
        crate::test_rex::agent_said(&home, "eu", "block:9");
        (home, agent_rex(dir, ""), id)
    }

    /// A fake `rex` whose panes run pid 5, after `arms`.
    fn agent_rex(dir: &std::path::Path, arms: &str) -> RexCli {
        crate::test_rex::script(
            dir,
            &format!("{arms}{}\n  *) exit 0 ;;", crate::test_rex::AGENT_RUNNING),
        )
    }

    /// The lines typed into tabs, from the fake `rex`'s log.
    fn typed(dir: &std::path::Path) -> Vec<String> {
        crate::test_rex::calls(dir)
            .lines()
            .filter(|l| l.starts_with("send "))
            .map(str::to_owned)
            .collect()
    }

    #[test]
    fn a_second_board_answer_to_one_question_is_refused_and_not_typed() {
        // Q33: the board sent the same choice twice before its next refresh.
        // The answer used to be typed before it was recorded, so the second
        // call typed it again and only then found nothing open.
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, rex, id) = sous_with_questions(tmp.path());
        let send = || {
            let choice = "yes, after the switch-over";
            answer_in(
                &home,
                &rex,
                "eu-sous",
                Some(1),
                choice,
                AnswerBy::Owner,
                None,
            )
        };
        assert!(send().is_ok());
        let again = send().map_err(|e| e.to_string());
        assert_eq!(
            again,
            Err("Q1 is already answered: yes, after the switch-over".to_owned())
        );
        assert_eq!(
            typed(tmp.path()),
            [format!(
                "send -s block:9 -b block:9 Answer from {} (Q1): yes, after the switch-over",
                owner(&home)
            )]
        );
        let open: Vec<u32> = kitchn_core::questions(&home, &id)
            .iter()
            .filter(|q| q.is_open())
            .map(|q| q.n)
            .collect();
        assert_eq!(open, [2], "Q2 is untouched");
    }

    #[test]
    fn an_action_the_sous_chef_was_not_told_of_stays_in_its_feed() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, rex, id) = sous_with_questions(tmp.path());
        let answered = |n, text| {
            let held = home.lock().unwrap_or_else(|e| unreachable!("{e}"));
            kitchn_core::claim_answer(&home, &held, &id, Pick::One(n), text, "owner", "t2")
                .unwrap_or_else(|e| unreachable!("{e}"));
            drop(held);
            mark_delivered(&home, &id, &[n]).unwrap_or_else(|e| unreachable!("{e}"));
        };
        let untold = || -> Vec<String> {
            kitchn_core::recent_activity(&home, &id, 10)
                .into_iter()
                .map(|a| a.text)
                .filter(|t| t.starts_with("the sous-chef was not told of the answer to "))
                .collect()
        };
        let act = |n| {
            let done = Ok("done".to_owned());
            acted(&home, &rex, "eu", n, AnswerBy::Owner, done)
        };
        answered(1, "not now");
        assert!(act(1).is_ok());
        assert!(untold().is_empty(), "it was told");

        // Its outbox cannot be written: a file stands where the folder goes.
        let outbox = home.root().join("sous/eu/outbox");
        std::fs::remove_dir_all(&outbox).unwrap_or_else(|e| unreachable!("{e}"));
        std::fs::write(&outbox, "").unwrap_or_else(|e| unreachable!("{e}"));
        answered(2, "main");
        assert!(act(2).is_ok(), "the action stands");
        let kept = untold();
        assert_eq!(kept.len(), 1, "{kept:?}");
        assert!(kept[0].contains("the answer to Q2: "), "{kept:?}");
    }

    #[test]
    fn an_answer_to_a_sous_chef_not_identified_is_recorded_and_queued() {
        // A sous-chef started before agent records: no record, and the
        // pane's program (pid 5, not this user's) shows no KR_TASK.
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, rex, id) = sous_with_questions(tmp.path());
        std::fs::remove_file(home.root().join("beats/eu-sous.json"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let choice = "yes, after the switch-over";
        let sent = answer_in(
            &home,
            &rex,
            "eu-sous",
            Some(1),
            choice,
            AnswerBy::Owner,
            None,
        );
        assert!(sent.is_ok(), "{sent:?}");
        assert!(typed(tmp.path()).is_empty(), "nothing typed");
        let q1 = kitchn_core::questions(&home, &id)
            .into_iter()
            .find(|q| q.n == 1)
            .unwrap_or_else(|| unreachable!());
        assert_eq!(q1.delivered(), Some(choice), "recorded");
        let outbox = home.root().join("sous/eu/outbox");
        let queued: Vec<String> = std::fs::read_dir(&outbox)
            .unwrap_or_else(|e| unreachable!("{e}"))
            .filter_map(|e| std::fs::read_to_string(e.ok()?.path()).ok())
            .collect();
        let line = format!("Answer from {} (Q1): {choice}", owner(&home));
        assert!(
            matches!(queued.as_slice(), [one] if one.contains(&line)),
            "{queued:?}"
        );
        // Under the question's own key: queued again after a stop, it is
        // the same line, not a second one.
        let key = crate::outbox::Key::answer(&id, &[1]).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(outbox.join(format!("{key}.json")).is_file());
        // Answered again: refused, and not queued twice.
        let again = answer_in(&home, &rex, "eu-sous", Some(1), "no", AnswerBy::Owner, None);
        assert!(again.is_err());
        let count = std::fs::read_dir(&outbox).map_or(0, Iterator::count);
        assert_eq!(count, 1);
    }

    #[test]
    fn of_concurrent_answers_to_one_question_exactly_one_is_typed() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, rex, id) = sous_with_questions(tmp.path());
        let oks = std::thread::scope(|s| {
            let runs: Vec<_> = (0..6)
                .map(|i| {
                    let (home, rex) = (home.clone(), rex.clone());
                    s.spawn(move || {
                        let text = format!("choice {i}");
                        answer_in(
                            &home,
                            &rex,
                            "eu-sous",
                            Some(1),
                            &text,
                            AnswerBy::Owner,
                            None,
                        )
                        .is_ok()
                    })
                })
                .collect();
            runs.into_iter()
                .map(|r| r.join().unwrap_or(false))
                .filter(|ok| *ok)
                .count()
        });
        assert_eq!(oks, 1);
        let lines = typed(tmp.path());
        assert_eq!(lines.len(), 1, "{lines:?}");
        let stored = kitchn_core::questions(&home, &id)
            .first()
            .and_then(|q| q.answer.clone())
            .unwrap_or_default();
        assert!(
            lines
                .first()
                .is_some_and(|l| l.ends_with(&format!(": {stored}"))),
            "the typed answer is the recorded one: {lines:?} / {stored}"
        );
    }

    #[test]
    fn a_relayed_answer_is_recorded_once_and_typed_nowhere() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, rex, _) = sous_with_questions(tmp.path());
        let relay = |n| {
            let by = AnswerBy::OwnerInChat;
            answer_in(&home, &rex, "eu-sous", n, "not now", by, Some("eu-sous"))
        };
        assert!(relay(Some(2)).is_ok());
        let again = relay(Some(2)).map_err(|e| e.to_string());
        assert_eq!(again, Err("Q2 is already answered: not now".to_owned()));
        // Without a number it takes what is still open, once.
        assert!(relay(None).is_ok());
        let none = relay(None).map_err(|e| e.to_string());
        assert_eq!(none, Err("eu-sous has no open question".to_owned()));
        assert_eq!(typed(tmp.path()), [] as [String; 0]);
    }

    /// A house with the `eu` sous-chef and a gardener of `eu` whose
    /// approval request is Q2 (Q1 an ordinary question), and a fake `rex`.
    fn gardener_asking(dir: &std::path::Path) -> (Home, RexCli, TaskMeta) {
        let home = Home::new(dir.join("home"));
        crate::sous::Sous::new(&home, "eu")
            .save(&crate::sous::SousMeta {
                name: "eu".into(),
                root: "/r/eu".into(),
                ..crate::sous::SousMeta::default()
            })
            .unwrap_or_else(|e| unreachable!("{e}"));
        let mut meta: TaskMeta = serde_json::from_value(serde_json::json!({
            "id": "eu-plan-x", "role": "gardener", "repo": "acme/eu", "root": "/r/eu",
            "agent": "claude", "block": "block:2"
        }))
        .unwrap_or_else(|e| unreachable!("{e}"));
        home.save(&meta).unwrap_or_else(|e| unreachable!("{e}"));
        kitchn_core::ask(
            &home,
            &mut meta,
            kitchn_core::Asking::text("Which base?"),
            "t1",
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        let n = crate::approval::testing::asked(
            &home,
            &mut meta,
            &["create issue \"Export\"".into()],
            serde_json::json!({"issues": ["Export"]}),
        );
        assert_eq!(n, 2);
        (home, crate::test_rex::script(dir, "  *) exit 0 ;;"), meta)
    }

    #[test]
    fn only_the_owner_answers_a_workers_approval_request() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, rex, meta) = gardener_asking(tmp.path());
        let id = meta.id.as_str();
        let send = |only, by, caller| answer_in(&home, &rex, id, only, "do all of it", by, caller);
        let refused = |r: Result<()>| {
            r.err()
                .map_or_default(|e| format!("{e:#}"))
                .contains("only the owner answers Q2")
        };
        // Named: the sous-chef within its authority, the worker itself as
        // owner, another project's sous-chef relaying are refused.
        assert!(refused(send(Some(2), AnswerBy::SousChef, Some("eu-sous"))));
        let itself = send(Some(2), AnswerBy::Owner, Some(id))
            .err()
            .map_or_default(|e| e.to_string());
        assert!(itself.contains("is a worker: only the owner"), "{itself}");
        // On any question of its own, not only the gated one.
        let ordinary = send(Some(1), AnswerBy::Owner, Some(id));
        assert!(ordinary.is_err_and(|e| e.to_string().contains("is a worker")));
        // A relay from a sous-chef kitchn does not know is refused before
        // the approval is looked at.
        let stranger = send(Some(2), AnswerBy::OwnerInChat, Some("fr-sous"))
            .err()
            .map_or_default(|e| e.to_string());
        assert!(stranger.contains("is no task kitchn knows"), "{stranger}");
        assert!(typed(tmp.path()).is_empty(), "nothing typed");
        let open = |n: u32| {
            kitchn_core::questions(&home, &meta.id)
                .iter()
                .any(|q| q.n == n && q.is_open())
        };
        // Unnumbered, it takes the other open question and never Q2.
        assert!(send(None, AnswerBy::SousChef, Some("eu-sous")).is_ok());
        assert!(!open(1) && open(2));
        // With only Q2 left, an unnumbered answer touches nothing, even
        // the owner's.
        let unnamed = send(None, AnswerBy::Owner, Some("eu-board"))
            .err()
            .map_or_default(|e| e.to_string());
        assert!(unnamed.contains("naming it (--q 2)"), "{unnamed}");
        assert!(open(2));
        // The owner, from the board, naming it.
        assert!(send(Some(2), AnswerBy::Owner, Some("eu-board")).is_ok());
        let q2 = kitchn_core::questions(&home, &meta.id)
            .into_iter()
            .find(|q| q.n == 2)
            .unwrap_or_else(|| unreachable!("asked"));
        assert_eq!(q2.answered_by.as_deref(), Some("owner"));
        assert_eq!(typed(tmp.path()).len(), 2);
    }

    #[test]
    fn an_unreadable_approval_request_refuses_every_answer() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, rex, meta) = gardener_asking(tmp.path());
        std::fs::write(home.task_dir(&meta.id).join(crate::approval::REQUEST), "{")
            .unwrap_or_else(|e| unreachable!("{e}"));
        // Numbered or not, the owner's or the sous-chef's: nothing taken.
        for (only, by, caller) in [
            (Some(2), AnswerBy::Owner, Some("eu-board")),
            (Some(1), AnswerBy::SousChef, Some("eu-sous")),
            (None, AnswerBy::SousChef, Some("eu-sous")),
        ] {
            let e = answer_in(
                &home,
                &rex,
                meta.id.as_str(),
                only,
                "do all of it",
                by,
                caller,
            )
            .err()
            .map_or_default(|e| e.to_string());
            assert!(e.contains("cannot tell whether"), "{e}");
        }
        assert!(typed(tmp.path()).is_empty(), "nothing typed");
        assert!(
            kitchn_core::questions(&home, &meta.id)
                .iter()
                .all(kitchn_core::Question::is_open)
        );
    }

    #[test]
    fn an_unnumbered_answer_is_refused_while_several_questions_are_open() {
        // An answer is written for one question: with two open beside the
        // approval, kitchn lists them and records nothing.
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, rex, mut meta) = gardener_asking(tmp.path());
        kitchn_core::ask(&home, &mut meta, kitchn_core::Asking::text("Squash?"), "t2")
            .unwrap_or_else(|e| unreachable!("{e}"));
        let open = || -> Vec<u32> {
            kitchn_core::questions(&home, &meta.id)
                .iter()
                .filter(|q| q.is_open())
                .map(|q| q.n)
                .collect()
        };
        for by in [AnswerBy::SousChef, AnswerBy::Owner] {
            let refused = answer_in(&home, &rex, "eu-plan-x", None, "yes", by, Some("eu-sous"))
                .map_err(|e| e.to_string());
            assert_eq!(
                refused,
                Err(
                    "eu-plan-x has 2 open questions; pass --q <n> to answer one: \
                     Q1 Which base? · Q3 Squash?"
                        .to_owned()
                ),
                "{by:?}"
            );
            assert_eq!(open(), [1, 2, 3], "nothing recorded");
        }
        // Named, it settles that one alone; then the other is the one left.
        let by = AnswerBy::SousChef;
        assert!(
            answer_in(
                &home,
                &rex,
                "eu-plan-x",
                Some(3),
                "yes",
                by,
                Some("eu-sous")
            )
            .is_ok()
        );
        assert_eq!(open(), [1, 2]);
        assert!(answer_in(&home, &rex, "eu-plan-x", None, "main", by, Some("eu-sous")).is_ok());
        assert_eq!(open(), [2], "only the approval stays open");
    }

    #[test]
    fn an_unnumbered_relay_takes_the_one_question_beside_an_approval() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, rex, meta) = gardener_asking(tmp.path());
        let by = AnswerBy::OwnerInChat;
        let relay = || answer_in(&home, &rex, "eu-plan-x", None, "main", by, Some("eu-sous"));
        assert!(relay().is_ok());
        let open: Vec<u32> = kitchn_core::questions(&home, &meta.id)
            .iter()
            .filter(|q| q.is_open())
            .map(|q| q.n)
            .collect();
        assert_eq!(open, [2], "the approval is left to a numbered answer");
        let again = relay().err().map_or_default(|e| e.to_string());
        assert!(again.contains("naming it (--q 2)"), "{again}");
    }

    #[test]
    fn the_sous_chef_relays_the_owners_answer_to_an_approval_request() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, rex, meta) = gardener_asking(tmp.path());
        let by = AnswerBy::OwnerInChat;
        let relayed = answer_in(
            &home,
            &rex,
            "eu-plan-x",
            Some(2),
            "none of it",
            by,
            Some("eu-sous"),
        );
        assert!(relayed.is_ok(), "{relayed:?}");
        let q2 = kitchn_core::questions(&home, &meta.id)
            .into_iter()
            .find(|q| q.n == 2)
            .unwrap_or_else(|| unreachable!("asked"));
        assert_eq!(q2.answer.as_deref(), Some("none of it"));
        assert_eq!(q2.answered_by.as_deref(), Some("owner"));
    }

    #[test]
    fn relayed_implies_the_owner_and_refuses_the_sous_chef() {
        let by = |b, r| AnswerBy::from_cli(b, r).map_err(|e| e.to_string());
        assert_eq!(by(None, false), Ok(AnswerBy::SousChef));
        assert_eq!(by(Some(Answerer::SousChef), false), Ok(AnswerBy::SousChef));
        assert_eq!(by(Some(Answerer::Owner), false), Ok(AnswerBy::Owner));
        assert_eq!(by(None, true), Ok(AnswerBy::OwnerInChat));
        assert_eq!(by(Some(Answerer::Owner), true), Ok(AnswerBy::OwnerInChat));
        assert_eq!(
            by(Some(Answerer::SousChef), true),
            Err(
                "--relayed records the owner's words, not the sous-chef's: drop --by sous-chef"
                    .to_owned()
            )
        );
        assert_eq!(AnswerBy::OwnerInChat.recorded(), "owner");
    }

    #[test]
    fn a_relayed_answer_without_a_number_is_refused_while_several_are_open() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, rex, id) = sous_with_questions(tmp.path());
        let by = AnswerBy::OwnerInChat;
        let relay = || answer_in(&home, &rex, "eu-sous", None, "not now", by, Some("eu-sous"));
        let refused = relay().map_err(|e| e.to_string());
        assert_eq!(
            refused,
            Err("eu-sous has 2 open questions; pass --q <n> to answer one: \
                 Q1 Make it part of kitchn? · Q2 Which base?"
                .to_owned())
        );
        let open = || -> Vec<u32> {
            kitchn_core::questions(&home, &id)
                .iter()
                .filter(|q| q.is_open())
                .map(|q| q.n)
                .collect()
        };
        assert_eq!(open(), [1, 2], "nothing recorded");
        // A numbered relay settles one; then the other is the one left.
        assert!(answer_in(&home, &rex, "eu-sous", Some(1), "yes", by, Some("eu-sous")).is_ok());
        assert!(relay().is_ok());
        assert_eq!(open(), [] as [u32; 0]);
        let answers: Vec<Option<String>> = kitchn_core::questions(&home, &id)
            .into_iter()
            .map(|q| q.answer)
            .collect();
        assert_eq!(
            answers,
            [Some("yes".to_owned()), Some("not now".to_owned())]
        );
        assert!(typed(tmp.path()).is_empty(), "a relay is typed nowhere");
    }

    /// Registers the sous-chef of project `name`.
    fn sous_named(home: &Home, name: &str, root: &str) {
        crate::sous::Sous::new(home, name)
            .save(&crate::sous::SousMeta {
                name: name.into(),
                root: root.into(),
                ..crate::sous::SousMeta::default()
            })
            .unwrap_or_else(|e| unreachable!("{e}"));
    }

    #[test]
    fn a_relayed_answer_to_a_worker_takes_its_one_open_question() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("home"));
        // The cook's checkout is /r: project r, whose sous-chef is r-sous.
        sous_named(&home, "r", "/r");
        sous_named(&home, "eu", "/r/eu");
        let mut meta = marked_cook(&home);
        kitchn_core::ask(&home, &mut meta, kitchn_core::Asking::text("Rebase?"), "t1")
            .unwrap_or_else(|e| unreachable!("{e}"));
        let rex = crate::test_rex::script(tmp.path(), "  *) exit 0 ;;");
        let by = AnswerBy::OwnerInChat;
        let relay = |caller| {
            answer_in(&home, &rex, "r-c1", None, "yes", by, caller).map_err(|e| e.to_string())
        };
        // Only the project's own sous-chef relays.
        let refused =
            "only r's sous-chef relays the owner's answer; the owner answers with --by owner";
        for caller in [Some("eu-sous"), Some("r-c1"), None] {
            assert_eq!(relay(caller), Err(refused.to_owned()), "{caller:?}");
        }
        assert!(typed(tmp.path()).is_empty(), "a refused relay was typed");
        assert_eq!(relay(Some("r-sous")), Ok(()));
        assert_eq!(
            typed(tmp.path()),
            [format!(
                "send -s block:1 -b block:1 Answer from {} (in the sous-chef's tab) (Q1): yes",
                owner(&home)
            )]
        );
        assert_eq!(
            relay(Some("r-sous")),
            Err("r-c1 has no open question".to_owned())
        );
    }

    #[test]
    fn a_relay_to_another_projects_sous_chef_is_refused() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, rex, id) = sous_with_questions(tmp.path());
        sous_named(&home, "us", "/r/us");
        let by = AnswerBy::OwnerInChat;
        for caller in [Some("us-sous"), None] {
            let refused = answer_in(&home, &rex, "eu-sous", Some(1), "yes", by, caller);
            assert_eq!(
                refused.map_err(|e| e.to_string()),
                Err("only eu's sous-chef relays the owner's answer; the owner answers with --by owner".to_owned()),
                "{caller:?}"
            );
        }
        assert!(
            kitchn_core::questions(&home, &id)
                .iter()
                .all(kitchn_core::Question::is_open)
        );
    }

    #[test]
    fn a_relay_without_a_number_is_refused_over_an_unreadable_record() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, rex, id) = sous_with_questions(tmp.path());
        // Q2 answered: Q1 alone reads as open; a third line does not read.
        let by = AnswerBy::OwnerInChat;
        assert!(answer_in(&home, &rex, "eu-sous", Some(2), "no", by, Some("eu-sous")).is_ok());
        let file = home.task_dir(&id).join("questions.jsonl");
        let mut text = std::fs::read_to_string(&file).unwrap_or_else(|e| unreachable!("{e}"));
        text.push_str("{\"n\": 3, \"text\": \n");
        std::fs::write(&file, &text).unwrap_or_else(|e| unreachable!("{e}"));
        let refused = answer_in(&home, &rex, "eu-sous", None, "yes", by, Some("eu-sous"));
        let refused = refused.err().map_or_default(|e| e.to_string());
        assert!(
            refused.starts_with(&format!("task record {} is not valid", file.display())),
            "{refused}"
        );
        assert_eq!(
            std::fs::read_to_string(&file).ok(),
            Some(text),
            "the record is left as it was"
        );
        assert_eq!(typed(tmp.path()), [] as [String; 0]);
    }

    #[test]
    fn an_unnumbered_answer_to_a_worker_is_typed_once() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("home"));
        let mut meta = marked_cook(&home);
        kitchn_core::ask(&home, &mut meta, kitchn_core::Asking::text("Rebase?"), "t1")
            .unwrap_or_else(|e| unreachable!("{e}"));
        let rex = crate::test_rex::script(tmp.path(), "  *) exit 0 ;;");
        let by = AnswerBy::SousChef;
        let send = || answer_in(&home, &rex, "r-c1", None, "yes", by, Some("eu-sous"));
        assert!(send().is_ok());
        let again = send().map_err(|e| e.to_string());
        assert_eq!(again, Err("r-c1 has no open question".to_owned()));
        assert_eq!(
            typed(tmp.path()),
            ["send -s block:1 -b block:1 Answer from the sous-chef (Q1): yes"]
        );
        assert!(
            home.load(&meta.id)
                .is_ok_and(|m| m.extra_str("question_at").is_none())
        );
    }

    #[test]
    fn a_numbered_answer_to_a_worker_leaves_its_other_questions_open() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("home"));
        let mut meta = marked_cook(&home);
        for text in ["Rebase?", "Squash?"] {
            kitchn_core::ask(&home, &mut meta, kitchn_core::Asking::text(text), "t1")
                .unwrap_or_else(|e| unreachable!("{e}"));
        }
        let rex = crate::test_rex::script(tmp.path(), "  *) exit 0 ;;");
        let by = AnswerBy::SousChef;
        assert!(answer_in(&home, &rex, "r-c1", Some(2), "no", by, None).is_ok());
        let open: Vec<u32> = kitchn_core::questions(&home, &meta.id)
            .iter()
            .filter(|q| q.is_open())
            .map(|q| q.n)
            .collect();
        assert_eq!(open, [1]);
        assert!(
            home.load(&meta.id)
                .is_ok_and(|m| m.extra_str("question_at").is_some()),
            "still waiting on Q1"
        );
        let missing = answer_in(&home, &rex, "r-c1", Some(7), "no", by, None);
        assert_eq!(
            missing.map_err(|e| e.to_string()),
            Err("r-c1 has no Q7".to_owned())
        );
        assert_eq!(typed(tmp.path()).len(), 1);
    }

    #[test]
    fn a_failed_delivery_is_retried_and_then_refused() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, _, id) = sous_with_questions(tmp.path());
        let failing = agent_rex(tmp.path(), "  send\\ *) exit 1 ;;\n");
        std::fs::create_dir_all(tmp.path().join("ok")).unwrap_or_else(|e| unreachable!("{e}"));
        let ok = agent_rex(&tmp.path().join("ok"), "");
        let send = |rex: &RexCli| {
            answer_in(&home, rex, "eu-sous", Some(1), "yes", AnswerBy::Owner, None)
                .map_err(|e| format!("{e:#}"))
        };
        let failed = send(&failing);
        assert!(
            failed
                .as_ref()
                .is_err_and(|e| e.contains("Q1 was not delivered")),
            "{failed:?}"
        );
        assert!(
            kitchn_core::questions(&home, &id)
                .first()
                .is_some_and(|q| q.is_open() && q.delivering),
            "claimed, still open"
        );
        assert!(send(&ok).is_ok(), "the retry delivers it");
        assert_eq!(
            send(&ok),
            Err("Q1 is already answered: yes".to_owned()),
            "then it is refused"
        );
        let typed_ok = crate::test_rex::calls(&tmp.path().join("ok"));
        assert_eq!(
            typed_ok.lines().filter(|l| l.starts_with("send ")).count(),
            1
        );
    }

    #[test]
    fn an_answered_question_is_refused_even_with_its_tab_closed() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, rex, _) = sous_with_questions(tmp.path());
        assert!(
            answer_in(
                &home,
                &rex,
                "eu-sous",
                Some(1),
                "yes",
                AnswerBy::Owner,
                None
            )
            .is_ok()
        );
        let dir = tmp.path().join("closed");
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| unreachable!("{e}"));
        let closed = crate::test_rex::script(&dir, "  'block inspect'*|*process) exit 3 ;;");
        let again = answer_in(
            &home,
            &closed,
            "eu-sous",
            Some(1),
            "yes",
            AnswerBy::Owner,
            None,
        );
        assert_eq!(
            again.map_err(|e| e.to_string()),
            Err("Q1 is already answered: yes".to_owned())
        );
    }

    #[test]
    fn an_answer_to_a_closed_tab_records_nothing() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, _, id) = sous_with_questions(tmp.path());
        let rex = crate::test_rex::script(tmp.path(), "  'block inspect'*|*process) exit 3 ;;");
        let sent = answer_in(
            &home,
            &rex,
            "eu-sous",
            Some(1),
            "yes",
            AnswerBy::Owner,
            None,
        );
        assert!(sent.is_err());
        assert!(
            kitchn_core::questions(&home, &id)
                .iter()
                .all(kitchn_core::Question::is_open)
        );
        assert_eq!(typed(tmp.path()), [] as [String; 0]);
    }

    #[test]
    fn an_answer_is_never_typed_into_a_pane_its_agent_did_not_identify() {
        // A restored shell: refused, the answer left open.
        {
            let arm = r#"  *process) echo '{"child":{"pid":7,"name":"login"},"foreground":{"pid":8,"name":"zsh","argv0":"-zsh"}}'; exit 0 ;;"#;
            let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
            let (home, _, id) = sous_with_questions(tmp.path());
            let rex = crate::test_rex::script(tmp.path(), &format!("{arm}\n  *) exit 0 ;;"));
            let sent = answer_in(
                &home,
                &rex,
                "eu-sous",
                Some(1),
                "yes",
                AnswerBy::Owner,
                None,
            )
            .map_err(|e| format!("{e:#}"));
            assert!(
                sent.as_ref().is_err_and(|e| e.contains("not its agent")),
                "{arm}: {sent:?}"
            );
            assert!(typed(tmp.path()).is_empty(), "{arm}");
            assert!(
                kitchn_core::questions(&home, &id)
                    .iter()
                    .all(|q| q.is_open() && !q.delivering),
                "{arm}: still pending, unclaimed"
            );
        }
        // Another program, a Rex that cannot say: recorded, and queued
        // for when the agent is identified.
        for arm in [
            r#"  *process) echo '{"foreground":{"pid":9,"name":"vim"}}'; exit 0 ;;"#,
            "  *process) exit 1 ;;",
        ] {
            let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
            let (home, _, id) = sous_with_questions(tmp.path());
            let rex = crate::test_rex::script(tmp.path(), &format!("{arm}\n  *) exit 0 ;;"));
            let sent = answer_in(
                &home,
                &rex,
                "eu-sous",
                Some(1),
                "yes",
                AnswerBy::Owner,
                None,
            );
            assert!(sent.is_ok(), "{arm}: {sent:?}");
            assert!(typed(tmp.path()).is_empty(), "{arm}");
            assert!(
                kitchn_core::questions(&home, &id)
                    .iter()
                    .any(|q| q.n == 1 && q.delivered() == Some("yes")),
                "{arm}: recorded"
            );
            let queued =
                std::fs::read_dir(home.root().join("sous/eu/outbox")).map_or(0, Iterator::count);
            assert_eq!(queued, 1, "{arm}");
        }
    }

    #[test]
    fn an_order_clears_an_earlier_done_marker() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("home"));
        let meta = marked_cook(&home);
        let rex = crate::test_rex::script(tmp.path(), "  *) exit 0 ;;");
        let given = tell_in(&home, &rex, "r-c1", "one more thing");
        assert!(matches!(given, Ok(Given::Typed { .. })), "{given:?}");
        assert!(home.load(&meta.id).is_ok_and(|m| m.done.is_none()));
        assert!(
            crate::test_rex::calls(tmp.path())
                .contains("send -s block:1 -b block:1 Order from the sous-chef: one more thing")
        );
    }

    #[test]
    fn an_order_to_a_headless_run_is_refused_and_changes_nothing() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("home"));
        let rex = crate::test_rex::script(tmp.path(), "  *) exit 0 ;;");
        for (role, instead) in [
            (
                "expediter",
                "run kitchn expedite -C /r 7 --again --note \"<order>\"",
            ),
            ("commis", "ask again with kitchn research"),
            ("inspector", "tell the worker it inspects"),
        ] {
            let meta: TaskMeta = serde_json::from_value(serde_json::json!({
                "id": "r-h1", "role": role, "repo": "acme/app", "root": "/r",
                "agent": "codex", "block": "block:1", "pr": 7,
                "done": {"at": "2026-12-18T00:00:00Z", "why": "finished"}
            }))
            .unwrap_or_else(|e| unreachable!("{e}"));
            home.save(&meta).unwrap_or_else(|e| unreachable!("{e}"));
            let why = tell_in(&home, &rex, "r-h1", "look at the tests")
                .err()
                .map_or_default(|e| e.to_string());
            assert!(
                why.starts_with(&format!("r-h1 is a headless {role} run"))
                    && why.contains("nothing was sent")
                    && why.contains(instead),
                "{why}"
            );
            let kept = home.load(&meta.id);
            assert!(kept.is_ok_and(|m| m.done.is_some() && m.extra_str(kitchn_core::ORDER_AT).is_none()));
        }
        assert!(!crate::test_rex::calls(tmp.path()).contains("send "));
    }

    #[test]
    fn an_order_to_a_closed_tab_changes_nothing() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("home"));
        let meta = marked_cook(&home);
        let rex = crate::test_rex::script(tmp.path(), "  'block inspect'*|*process) exit 3 ;;");
        assert!(tell_in(&home, &rex, "r-c1", "hello").is_err());
        assert!(tell_in(&home, &rex, "r-c1", "  ").is_err());
        assert!(home.load(&meta.id).is_ok_and(|m| m.done.is_some()));
        assert!(!crate::test_rex::calls(tmp.path()).contains("send "));
    }

    #[test]
    fn an_order_waits_for_the_house_lock() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("home"));
        marked_cook(&home);
        let rex = crate::test_rex::script(tmp.path(), "  *) exit 0 ;;");
        let lock = home.lock().unwrap_or_else(|e| unreachable!("{e}"));
        let (h, r) = (home.clone(), rex.clone());
        let told = std::thread::spawn(move || tell_in(&h, &r, "r-c1", "go").is_ok());
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(!crate::test_rex::calls(tmp.path()).contains("send "));
        drop(lock);
        assert!(told.join().unwrap_or(false));
    }

    /// Whether the house lock is free while a line `give` types stands at
    /// its Enter.
    fn house_is_free_while(
        dir: &std::path::Path,
        home: &Home,
        give: impl FnOnce() -> bool + Send,
    ) -> bool {
        std::thread::scope(|s| {
            let given = s.spawn(give);
            crate::test_rex::typing(dir);
            let free = home.try_lock(std::time::Duration::from_secs(1));
            let free = free.unwrap_or_else(|e| unreachable!("{e}")).is_some();
            crate::test_rex::let_go(dir);
            assert!(given.join().unwrap_or(false), "the line was not given");
            free
        })
    }

    #[test]
    fn the_house_lock_is_free_while_an_order_is_typed() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("home"));
        let meta = marked_cook(&home);
        let cases = format!(
            "{}\n  *) exit 0 ;;",
            crate::test_rex::slow_enter(tmp.path())
        );
        let rex = crate::test_rex::script(tmp.path(), &cases);
        assert!(house_is_free_while(tmp.path(), &home, || {
            tell_in(&home, &rex, "r-c1", "go").is_ok()
        }));
        assert!(home.load(&meta.id).is_ok_and(|m| m.done.is_none()));
    }

    #[test]
    fn the_house_lock_is_free_while_an_answer_is_typed() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("home"));
        let meta = marked_cook(&home);
        let asking = kitchn_core::Asking::text("With tax?");
        kitchn_core::record_question(&home, &meta.id, asking, "t1")
            .unwrap_or_else(|e| unreachable!("{e}"));
        let cases = format!(
            "{}\n  *) exit 0 ;;",
            crate::test_rex::slow_enter(tmp.path())
        );
        let rex = crate::test_rex::script(tmp.path(), &cases);
        assert!(house_is_free_while(tmp.path(), &home, || {
            answer_in(
                &home,
                &rex,
                "r-c1",
                None,
                "yes",
                AnswerBy::SousChef,
                Some("r-sous"),
            )
            .is_ok()
        }));
        let kept = kitchn_core::questions(&home, &meta.id);
        assert_eq!(kept[0].delivered(), Some("yes"));
    }

    #[test]
    fn the_sous_chef_is_not_told_what_it_said_itself() {
        assert!(!echo_to_sous(
            "acme-sous",
            AnswerBy::SousChef,
            Some("acme-sous")
        ));
        assert!(!echo_to_sous(
            "acme-sous",
            AnswerBy::OwnerInChat,
            Some("acme-sous")
        ));
        assert!(!echo_to_sous("acme-sous", AnswerBy::OwnerInChat, None));
    }

    #[test]
    fn the_sous_chef_hears_answers_from_elsewhere() {
        assert!(
            echo_to_sous("acme-sous", AnswerBy::Owner, None),
            "the board"
        );
        assert!(echo_to_sous("acme-sous", AnswerBy::Owner, Some("acme-i3")));
        assert!(
            echo_to_sous("acme-sous", AnswerBy::Owner, Some("acme-sous")),
            "the board may run under the sous-chef's task"
        );
    }

    fn opts(list: &[&str]) -> Vec<String> {
        list.iter().map(|o| (*o).to_owned()).collect()
    }

    fn offered(list: &[&str], recommend: Option<u32>) -> Offered {
        checked_options(&opts(list), recommend).unwrap_or_else(|e| unreachable!("{e}"))
    }

    fn question(o: &Offered, recommended: Option<u32>, why: Option<&str>) -> kitchn_core::Question {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let id = TaskId::new("acme-sous").unwrap_or_else(|e| unreachable!("{e}"));
        let asking = kitchn_core::Asking {
            options: &o.labels,
            notes: &o.notes,
            recommended,
            why,
            ..kitchn_core::Asking::text("Which identity fix?")
        };
        kitchn_core::record_question(&home, &id, asking, "t1")
            .unwrap_or_else(|e| unreachable!("{e}"))
    }

    #[test]
    fn options_are_kept_on_one_line_with_their_recommendation() {
        let o = offered(&["push\n it", "not yet"], Some(1));
        assert_eq!(o.labels, ["push it", "not yet"]);
        assert_eq!(o.notes, [None, None]);
        assert_eq!(
            options_line(&question(&o, Some(1), None)),
            "1) push it (recommended) · 2) not yet"
        );
        assert_eq!(offered(&[], None), Offered::default());
    }

    #[test]
    fn an_option_is_split_into_its_pick_and_what_it_does() {
        let o = offered(
            &[
                "A now and B: set the repo identity today, and build per-project identity",
                "only A:  set the repo identity today ",
                "neither",
                // The first ": " splits; later ones stay in the description.
                "B: per-project identity: a later cook",
                // A colon with nothing after it is no description.
                "wait:",
            ],
            Some(1),
        );
        assert_eq!(o.labels, ["A now and B", "only A", "neither", "B", "wait"]);
        assert_eq!(
            o.notes,
            [
                Some("set the repo identity today, and build per-project identity".into()),
                Some("set the repo identity today".into()),
                None,
                Some("per-project identity: a later cook".into()),
                None,
            ]
        );
        let q = question(
            &o,
            Some(1),
            Some("Commits show the wrong author.\nTwo parts."),
        );
        assert_eq!(
            options_line(&q),
            "1) A now and B (recommended): set the repo identity today, and build per-project identity \
             · 2) only A: set the repo identity today · 3) neither \
             · 4) B: per-project identity: a later cook · 5) wait"
        );
        let meta: TaskMeta = serde_json::from_value(serde_json::json!({
            "id": "acme-c1", "role": "cook", "repo": "acme/app", "root": "/r/app",
            "agent": "claude"
        }))
        .unwrap_or_else(|e| unreachable!("{e}"));
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let line = sous_line(&Home::new(tmp.path()), &meta, &q);
        assert!(
            line.starts_with(
                "kitchn question from acme-c1 (acme-c1), Q1: Which identity fix? | why: Commits show the wrong author. Two parts. | options: 1) A now and B (recommended): "
            ),
            "{line}"
        );
    }

    #[test]
    fn bad_options_are_refused() {
        let refused = |list: &[String], rec| {
            checked_options(list, rec)
                .map_err(|e| e.to_string())
                .err()
                .unwrap_or_default()
        };
        assert!(refused(&opts(&["a", " "]), None).contains("is empty"));
        assert!(refused(&opts(&["a", ": does a thing"]), None).contains("no label"));
        assert!(refused(&opts(&["a", "b"]), Some(3)).contains("names no option"));
        assert!(refused(&opts(&["a", "b"]), Some(0)).contains("names no option"));
        assert!(refused(&opts(&["a"; 10]), None).contains("at most 9"));
        assert!(refused(&["x".repeat(121)], None).contains("label is longer"));
        // A long description is fine up to its own bound.
        assert!(checked_options(&[format!("x: {}", "y".repeat(300))], None).is_ok());
        assert!(refused(&[format!("x: {}", "y".repeat(301))], None).contains("--why"));
    }

    #[test]
    fn the_why_is_trimmed_bounded_and_keeps_its_lines() {
        assert_eq!(checked_why(None).ok(), Some(None));
        assert_eq!(checked_why(Some("  \n ")).ok(), Some(None));
        assert_eq!(
            checked_why(Some(" Two parts.\nFirst A. ")).ok(),
            Some(Some("Two parts.\nFirst A.".into()))
        );
        assert!(checked_why(Some(&"w".repeat(2001))).is_err());
    }

    #[test]
    fn one_line_joins_lines_and_spaces() {
        assert_eq!(one_line("Push\n the fix?\t now"), "Push the fix? now");
    }

    #[test]
    fn an_order_is_signed_once() {
        assert_eq!(
            unsigned("Message from the sous-chef, finding 1 decided"),
            "finding 1 decided"
        );
        assert_eq!(unsigned("Order from the sous-chef: stop"), "stop");
        assert_eq!(unsigned("Narrow your tests."), "Narrow your tests.");
        assert_eq!(unsigned("Message from the sous-chef"), "");
    }

    #[test]
    fn one_line_of_blank_is_empty() {
        assert_eq!(one_line(" \n\t "), "");
    }

    #[test]
    fn label_prefers_the_issue() {
        let mut m = TaskMeta {
            id: TaskId::new("r-i7").unwrap_or_else(|e| unreachable!("{e}")),
            role: kitchn_core::Role::Cook,
            repo: "o/r".into(),
            root: "/r".into(),
            worktree: None,
            agent: kitchn_core::Agent::Claude,
            window: None,
            block: None,
            issue: Some(7),
            pr: None,
            branch: None,
            subject: None,
            created_at: None,
            released_at: None,
            done: None,
            extra: std::collections::BTreeMap::new(),
        };
        assert_eq!(label(&m), "cook #7");
        m.issue = None;
        assert_eq!(label(&m), "r-i7");
    }

    #[test]
    fn asking_says_whom_and_to_stop_on_its_own_line() {
        let look = crate::human::Look::plain("2026-12-18T15:00:00Z", "/h");
        assert_eq!(
            asked(&look, "the sous-chef as Q1"),
            "asked the sous-chef as Q1\n  stop here: the answer arrives in this terminal\n"
        );
        let fancy = crate::human::Look {
            fancy: true,
            ..look
        };
        assert!(asked(&fancy, "x").starts_with("\x1b[35m?\x1b[0m asked x\n"));
    }

    #[test]
    fn an_answer_echoes_what_was_sent_and_starts_as_the_board_reads_it() {
        let look = crate::human::Look::plain("2026-12-18T15:00:00Z", "/h");
        let said = answer_said(
            &look,
            "shop-i8 (#8 cart total)",
            "Q1",
            "with tax",
            Some(crate::sous::Delivery::Told),
        );
        assert_eq!(
            said,
            "answered Q1 of shop-i8 (#8 cart total): with tax\n  its sous-chef was told\n"
        );
        assert_eq!(
            answer_said(&look, "the sous-chef", "Q3, Q4", "yes", None),
            "answered Q3, Q4 of the sous-chef: yes\n"
        );
        let off = answer_said(
            &look,
            "shop-i8 (x)",
            "Q1",
            "no",
            Some(crate::sous::Delivery::Off),
        );
        assert!(off.ends_with(
            "\n  recorded; the sous-chef is off, so it was not told (kitchn souschef on)\n"
        ));
        let queued = answer_said(
            &look,
            "shop-i8 (x)",
            "Q1",
            "no",
            Some(crate::sous::Delivery::Queued),
        );
        assert!(queued.ends_with("\n  its sous-chef is told once it can take it\n"));
    }

    /// A house with the cook `acme-c1` (running `agent` in `block:1`)
    /// whose dialog `asked` was filed as Q1, and a fake `rex` whose screen
    /// shows `shown` one capture after another, the last one from then on.
    fn dialog_asked(
        dir: &std::path::Path,
        agent: &str,
        asked: &str,
        shown: &[&str],
    ) -> (Home, RexCli, TaskId) {
        let home = Home::new(dir.join("home"));
        let meta: TaskMeta = serde_json::from_value(serde_json::json!({
            "id": "acme-c1", "role": "cook", "repo": "acme/app", "root": "/r/app",
            "agent": agent, "block": "block:1"
        }))
        .unwrap_or_else(|e| unreachable!("{e}"));
        home.save(&meta).unwrap_or_else(|e| unreachable!("{e}"));
        let dialog = crate::dialog::parse(asked).unwrap_or_else(|| unreachable!("no dialog"));
        let filed = crate::dialog::file(&home, &meta.id, &dialog, "")
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(filed.map(|(_, q)| q.n), Some(1));
        for (n, screen) in (1..).zip(shown) {
            std::fs::write(dir.join(format!("screen.{n}")), screen)
                .unwrap_or_else(|e| unreachable!("{e}"));
        }
        let last = shown.last().copied().unwrap_or_default();
        std::fs::write(dir.join("screen.last"), last).unwrap_or_else(|e| unreachable!("{e}"));
        let d = dir.display();
        let rex = crate::test_rex::script(
            dir,
            &format!(
                "  capture*) n=$(cat '{d}/count' 2>/dev/null || echo 0); n=$((n+1)); echo $n > '{d}/count'; \
                 f='{d}/screen.'$n; [ -f \"$f\" ] || f='{d}/screen.last'; cat \"$f\"; exit 0 ;;\n  *) exit 0 ;;"
            ),
        );
        (home, rex, meta.id)
    }

    const DIALOG: &str = include_str!("../tests/fixtures/dialogs/claude-question.txt");
    const TWO_DIALOG: &str = include_str!("../tests/fixtures/dialogs/claude-two-questions.txt");
    const NEXT_DIALOG: &str = include_str!("../tests/fixtures/dialogs/claude-second-question.txt");
    const PERMISSION: &str = include_str!("../tests/fixtures/dialogs/claude-permission.txt");
    const CODEX_DIALOG: &str = include_str!("../tests/fixtures/dialogs/codex-approval.txt");
    /// Claude's prompt once its dialog has closed.
    const PROMPT_FREE: &str = crate::test_rex::PROMPT;

    /// Every key the fake `rex` was asked to type or press.
    fn keys(dir: &std::path::Path) -> Vec<String> {
        crate::test_rex::calls(dir)
            .lines()
            .filter(|l| l.starts_with("send"))
            .map(str::to_owned)
            .collect()
    }

    fn answer_dialog(home: &Home, rex: &RexCli, text: &str, by: AnswerBy) -> Result<(), String> {
        answer_in(home, rex, "acme-c1", None, text, by, None).map_err(|e| format!("{e:#}"))
    }

    fn open_questions(home: &Home, id: &TaskId) -> Vec<u32> {
        kitchn_core::questions(home, id)
            .iter()
            .filter(|q| q.is_open())
            .map(|q| q.n)
            .collect()
    }

    #[test]
    fn an_answer_to_a_dialog_selects_its_option_by_number() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, rex, id) = dialog_asked(tmp.path(), "claude", DIALOG, &[DIALOG]);
        assert_eq!(
            answer_dialog(&home, &rex, "green", AnswerBy::SousChef),
            Ok(())
        );
        // Claude's dialog takes the number alone: no Enter after it.
        assert_eq!(keys(tmp.path()), ["send -s block:1 -b block:1 2"]);
        let q = kitchn_core::questions(&home, &id);
        assert_eq!(q.first().and_then(|q| q.delivered()), Some("green"));
        let meta = home.load(&id).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(meta.extra_str("question_at"), None, "nothing left waiting");
    }

    #[test]
    fn an_answers_order_is_typed_once_its_dialog_has_closed() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let screens = [DIALOG, DIALOG, PROMPT_FREE];
        let (home, rex, _) = dialog_asked(tmp.path(), "claude", DIALOG, &screens);
        let said = answer_dialog(
            &home,
            &rex,
            "2: and use the darker shade",
            AnswerBy::SousChef,
        );
        assert_eq!(said, Ok(()));
        assert_eq!(
            keys(tmp.path()),
            [
                "send -s block:1 -b block:1 2",
                "send -s block:1 -b block:1 Answer from the sous-chef (Q1): and use the darker shade",
                "send-key -s block:1 -b block:1 enter",
            ]
        );
    }

    #[test]
    fn an_order_is_never_typed_into_the_next_question() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let screens = [TWO_DIALOG, NEXT_DIALOG];
        let (home, rex, id) = dialog_asked(tmp.path(), "claude", TWO_DIALOG, &screens);
        let said = answer_dialog(&home, &rex, "1: and rebase first", AnswerBy::SousChef);
        assert_eq!(said, Ok(()), "the option was delivered");
        assert_eq!(keys(tmp.path()), ["send -s block:1 -b block:1 1"]);
        // The question that took its place is filed in turn.
        let qs = kitchn_core::questions(&home, &id);
        let texts: Vec<(u32, &str, bool)> = qs
            .iter()
            .map(|q| (q.n, q.text.as_str(), q.is_open()))
            .collect();
        assert_eq!(
            texts,
            [
                (1, "Which base branch?", false),
                (2, "Run the e2e tests?", true)
            ]
        );
    }

    #[test]
    fn free_text_goes_into_the_dialogs_own_field() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, rex, _) = dialog_asked(tmp.path(), "claude", DIALOG, &[DIALOG]);
        assert_eq!(
            answer_dialog(&home, &rex, "acme teal", AnswerBy::SousChef),
            Ok(())
        );
        assert_eq!(
            keys(tmp.path()),
            [
                "send -s block:1 -b block:1 4",
                "send -s block:1 -b block:1 acme teal",
                "send-key -s block:1 -b block:1 enter",
            ]
        );
    }

    #[test]
    fn only_the_owner_answers_a_permission_prompt_and_never_for_good() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, rex, id) = dialog_asked(tmp.path(), "claude", PERMISSION, &[PERMISSION]);
        let q = kitchn_core::questions(&home, &id);
        assert_eq!(
            q.first().map(|q| q.options.clone()),
            Some(vec!["Yes".into(), "No".into()])
        );
        // The sous-chef, even naming a one-time option.
        let sous = answer_dialog(&home, &rex, "yes", AnswerBy::SousChef);
        assert!(sous.is_err_and(|e| e.contains("only the owner answers Q1")));
        // The owner, naming a lasting one by number or by name.
        for lasting in ["2", "3", "Yes, and don’t ask again for: git push *"] {
            let said = answer_dialog(&home, &rex, lasting, AnswerBy::Owner);
            assert!(said.is_err(), "{lasting}");
        }
        assert_eq!(keys(tmp.path()), Vec::<String>::new());
        assert_eq!(open_questions(&home, &id), [1]);
        assert_eq!(answer_dialog(&home, &rex, "yes", AnswerBy::Owner), Ok(()));
        assert_eq!(keys(tmp.path()), ["send -s block:1 -b block:1 1"]);
    }

    #[test]
    fn codex_confirms_the_chosen_option_with_enter() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, rex, _) = dialog_asked(tmp.path(), "codex", CODEX_DIALOG, &[CODEX_DIALOG]);
        assert_eq!(answer_dialog(&home, &rex, "1", AnswerBy::Owner), Ok(()));
        assert_eq!(
            keys(tmp.path()),
            [
                "send -s block:1 -b block:1 1",
                "send-key -s block:1 -b block:1 enter",
            ]
        );
    }

    #[test]
    fn an_answer_that_finds_its_dialog_gone_withdraws_the_question_and_types_nothing() {
        let shown = [
            (
                NEXT_DIALOG,
                "; the prompt there now comes as its own question",
            ),
            (PROMPT_FREE, ""),
        ];
        for (screen, next) in shown {
            let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
            let (home, rex, id) = dialog_asked(tmp.path(), "claude", DIALOG, &[screen]);
            assert_eq!(
                answer_dialog(&home, &rex, "2", AnswerBy::Owner),
                Err(format!(
                    "Q1's prompt is gone from acme-c1's screen: nothing was typed, and the question is withdrawn{next}"
                ))
            );
            assert_eq!(keys(tmp.path()), Vec::<String>::new());
            // Closed by kitchn, never as the owner's answer.
            let q = kitchn_core::questions(&home, &id);
            assert!(
                q.first().is_some_and(|q| !q.is_open()
                    && q.withdrawn().is_some()
                    && q.answered_by.as_deref() == Some("kitchn")),
                "{q:?}"
            );
            // A second answer, from a board not redrawn yet.
            let again = answer_in(&home, &rex, "acme-c1", Some(1), "2", AnswerBy::Owner, None);
            assert!(
                again.is_err_and(|e| e.to_string().starts_with("Q1 was withdrawn: ")),
                "told why"
            );
            assert_eq!(keys(tmp.path()), Vec::<String>::new());
        }
    }

    #[test]
    fn an_answer_to_a_dialog_that_cannot_be_read_keeps_the_question() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, rex, id) = dialog_asked(tmp.path(), "claude", DIALOG, &["\n"]);
        let said = answer_dialog(&home, &rex, "2", AnswerBy::Owner);
        assert!(said.is_err_and(|e| e.contains("nothing typed")));
        assert_eq!(keys(tmp.path()), Vec::<String>::new());
        let q = kitchn_core::questions(&home, &id);
        assert!(q.first().is_some_and(|q| q.answered_at.is_none()), "{q:?}");
    }

    /// The watcher looks while the answer's key is on its way and the
    /// dialog has closed under it already.
    #[test]
    fn an_answer_being_typed_is_not_withdrawn_under_it() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, _, id) = dialog_asked(tmp.path(), "claude", PERMISSION, &[PERMISSION]);
        let d = tmp.path().display();
        std::fs::write(tmp.path().join("now"), PERMISSION).unwrap_or_else(|e| unreachable!("{e}"));
        std::fs::write(tmp.path().join("after"), PROMPT_FREE)
            .unwrap_or_else(|e| unreachable!("{e}"));
        let rex = crate::test_rex::script(
            tmp.path(),
            &format!(
                "  capture*) cat '{d}/now'; exit 0 ;;\n  send*) cp '{d}/after' '{d}/now'; : > '{d}/typing'; n=0; while [ ! -e '{d}/go' ] && [ $n -lt 600 ]; do sleep 0.05; n=$((n+1)); done; exit 0 ;;\n  *) exit 0 ;;"
            ),
        );
        let look = || {
            let meta = home.load(&id).unwrap_or_else(|e| unreachable!("{e}"));
            let seen = kitchn_core::Observation {
                state: kitchn_core::TaskState::Working,
                cause: kitchn_core::Cause::RexStatus("working".into()),
                result: kitchn_core::Mark::Missing,
            };
            crate::dialog::follow(&home, &rex, &meta, &seen, &seen.state.clone());
        };
        let answered = std::thread::scope(|s| {
            let answer = s.spawn(|| answer_dialog(&home, &rex, "yes", AnswerBy::Owner));
            crate::test_rex::typing(tmp.path());
            look();
            let q = kitchn_core::questions(&home, &id);
            crate::test_rex::let_go(tmp.path());
            assert_eq!(
                q.first()
                    .map(|q| (q.is_open(), q.answer.clone(), q.answered_by.clone())),
                Some((true, Some("yes".into()), Some("owner".into()))),
                "still the owner's, on its way"
            );
            answer.join().unwrap_or_else(|_| unreachable!("panicked"))
        });
        assert_eq!(answered, Ok(()));
        look();
        let q = kitchn_core::questions(&home, &id);
        assert_eq!(
            q.first().map(|q| (q.delivered(), q.answered_by.as_deref())),
            Some((Some("yes"), Some("owner")))
        );
        assert_eq!(keys(tmp.path()).len(), 1);
    }

    #[test]
    fn a_dialog_answer_the_dialog_cannot_take_records_nothing() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, rex, id) = dialog_asked(tmp.path(), "codex", CODEX_DIALOG, &[CODEX_DIALOG]);
        let said = answer_dialog(&home, &rex, "maybe later", AnswerBy::Owner);
        assert!(said.is_err_and(|e| e.contains("names none of the dialog's options")));
        assert_eq!(keys(tmp.path()), Vec::<String>::new());
        assert_eq!(open_questions(&home, &id), [1]);
    }
}
