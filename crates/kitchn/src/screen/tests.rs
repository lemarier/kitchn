use std::path::Path;

use super::*;

mod shaded;

/// Captured from Claude Code 2.1.355: idle at its prompt.
const PROMPT: &str = include_str!("../../tests/fixtures/screens/claude-prompt.txt");
/// Captured: text typed, not sent.
const DRAFT: &str = include_str!("../../tests/fixtures/screens/claude-draft.txt");
/// Captured: mid-turn, one line queued by Claude itself.
const QUEUED: &str = include_str!("../../tests/fixtures/screens/claude-queued.txt");
/// Captured: the help, a card closed with esc.
const HELP: &str = include_str!("../../tests/fixtures/screens/claude-help-card.txt");
/// Captured: the folder-trust prompt, its options unnumbered.
const TRUST: &str = include_str!("../../tests/fixtures/screens/claude-trust.txt");
/// Written in the help card's layout: an announcement.
const TRUST_WORKTREE: &str = include_str!("../../tests/fixtures/screens/claude-trust-worktree.txt");
const CODEX_TRUST: &str =
    include_str!("../../../kitchn-core/tests/fixtures/screens/codex-trust.txt");
const CODEX_TRUST_WORKTREE: &str =
    include_str!("../../tests/fixtures/screens/codex-trust-worktree.txt");
const ANNOUNCEMENT: &str = include_str!("../../tests/fixtures/screens/claude-announcement.txt");
/// Written in the trust prompt's layout, with the text of Claude Code's own
/// resume question.
const RESUME: &str = include_str!("../../tests/fixtures/screens/claude-resume.txt");
/// Captured from Codex 0.177: idle, its placeholder in the prompt.
const CODEX: &str = include_str!("../../tests/fixtures/screens/codex-prompt.txt");
/// Captured: Codex's update menu.
const CODEX_UPDATE_WIDE: &str = include_str!("../../tests/fixtures/screens/codex-update-wide.txt");
const CODEX_UPDATE: &str = include_str!("../../tests/fixtures/screens/codex-update.txt");
const PERMISSION: &str = include_str!("../../tests/fixtures/dialogs/claude-permission.txt");
const QUESTION: &str = include_str!("../../tests/fixtures/dialogs/claude-question.txt");
const CODEX_APPROVAL: &str = include_str!("../../tests/fixtures/dialogs/codex-approval.txt");
const CODEX_CENTER: &str =
    include_str!("../../../kitchn-core/tests/fixtures/screens/codex-command-center.txt");

fn ok<T, E: std::fmt::Display>(r: std::result::Result<T, E>) -> T {
    r.unwrap_or_else(|e| unreachable!("{e}"))
}

/// What `screen` shows, read as plain text only.
fn classify(screen: &str) -> Showing {
    super::classify(&rows::plain(screen))
}

fn block() -> BlockId {
    ok(BlockId::new("block:1"))
}

#[test]
fn an_empty_prompt_is_free_idle_or_mid_turn() {
    assert_eq!(classify(PROMPT), Showing::Prompt);
    // Both as Rex gives them with their styles: the placeholder is dim, the
    // same text typed is not.
    let queued = "Press up to edit queued messages";
    let codex = "Ask Codex to do anything";
    for (screen, text, before, typed) in [
        (
            QUEUED,
            queued,
            "\u{1b}[0m\u{1b}[38;2;169;171;174m❯\u{a0}\u{1b}[0m\u{1b}[2m",
            "\u{1b}[0m\u{1b}[38;2;169;171;174m❯\u{a0}\u{1b}[0m",
        ),
        (
            CODEX,
            codex,
            "\u{1b}[1m\u{1b}[48;2;48;44;57m›\u{1b}[0m \u{1b}[2m\u{1b}[48;2;48;44;57m",
            "\u{1b}[1m\u{1b}[48;2;48;44;57m›\u{1b}[0m\u{1b}[48;2;48;44;57m ",
        ),
    ] {
        for (before, shown) in [
            (before, Showing::Prompt),
            (typed, Showing::Draft(text.to_owned())),
        ] {
            let tmp = ok(tempfile::tempdir());
            let vt = tmp.path().join("vt");
            let mark = screen
                .lines()
                .find(|l| l.contains(text))
                .unwrap_or_else(|| unreachable!("{text}"));
            let drawn = screen.replace(mark, &format!("{before}{text}\u{1b}[0m"));
            ok(std::fs::write(&vt, drawn.replace('\n', "\r\n")));
            ok(std::fs::write(tmp.path().join("screen"), screen));
            let styled = crate::test_rex::script(
                tmp.path(),
                &format!(
                    "  capture*vt) cat '{}'; exit 0 ;;\n  capture*) cat '{}'; exit 0 ;;",
                    vt.display(),
                    tmp.path().join("screen").display()
                ),
            );
            assert_eq!(ok(showing(&styled, &block())), Some(shown), "{before:?}");
        }
    }
}

#[test]
fn unsent_text_is_a_draft_over_all_its_lines() {
    assert_eq!(classify(DRAFT), Showing::Draft("half typed line".into()));
    let two = PROMPT.replace("❯\u{a0}\n", "❯\u{a0}first line\n  second line\n");
    assert_ne!(two, PROMPT);
    assert_eq!(
        classify(&two),
        Showing::Draft("first line second line".into())
    );
}

#[test]
fn each_dialog_is_told_apart() {
    for (screen, kind) in [
        (
            RESUME,
            Kind::Resume {
                full_selected: false,
            },
        ),
        (ANNOUNCEMENT, Kind::Card),
        (HELP, Kind::Card),
        (PERMISSION, Kind::Permission),
        (CODEX_APPROVAL, Kind::Permission),
        (QUESTION, Kind::Question),
        (TRUST, Kind::Trust),
        (TRUST_WORKTREE, Kind::Trust),
        (CODEX_TRUST, Kind::Trust),
        (CODEX_TRUST_WORKTREE, Kind::Trust),
        (CODEX_UPDATE, Kind::Update),
        (CODEX_UPDATE_WIDE, Kind::Update),
    ] {
        assert_eq!(classify(screen), Showing::Dialog(kind), "{screen}");
    }
}

#[test]
fn a_dialog_below_an_older_prompt_is_the_dialog() {
    for dialog in [RESUME, ANNOUNCEMENT, PERMISSION, TRUST] {
        let screen = format!("{PROMPT}\n{dialog}");
        assert!(matches!(classify(&screen), Showing::Dialog(_)), "{screen}");
        // And once it closed, the prompt below it.
        let closed = format!("{screen}\n{PROMPT}");
        assert_eq!(classify(&closed), Showing::Prompt, "{closed}");
    }
}

#[test]
fn the_resume_question_says_which_option_is_selected() {
    let full = RESUME
        .replace(" ❯ Resume from", "   Resume from")
        .replace("   Resume full", " ❯ Resume full");
    let numbered = full
        .replace("Resume from", "1. Resume from")
        .replace("Resume full session as", "2. Resume full session as");
    for screen in [full, numbered] {
        assert_eq!(
            classify(&screen),
            Showing::Dialog(Kind::Resume {
                full_selected: true
            }),
            "{screen}"
        );
    }
    // An agent only talking about it is at its prompt.
    let talk = format!("⏺ Pick Resume from summary or\n  Resume full session.\n\n{PROMPT}");
    assert_eq!(classify(&talk), Showing::Prompt);
}

#[test]
fn an_answered_dialog_above_the_current_one_is_not_read() {
    let numbered = RESUME
        .replace("Resume from", "1. Resume from")
        .replace("Resume full session as", "2. Resume full session as");
    let no_keys = RESUME.replace("enter to confirm · esc to cancel", "");
    for older in [RESUME, &numbered, &no_keys, PERMISSION] {
        for (current, kind) in [(TRUST, Kind::Trust), (ANNOUNCEMENT, Kind::Card)] {
            assert_eq!(
                classify(&format!("{older}\n{current}")),
                Showing::Dialog(kind),
                "{older}\n{current}"
            );
        }
    }
    assert_eq!(
        classify(&format!("{TRUST}\n{RESUME}")),
        Showing::Dialog(Kind::Resume {
            full_selected: false
        })
    );
}

#[test]
fn a_screen_not_known_is_no_prompt() {
    for screen in [
        "",
        "\n\n",
        CODEX_CENTER,
        "Last login: Mon Dec 21 on ttys001\n~/src/shop $ ",
        "❯ npm test",
        // Shell mode: a line would run as a command.
        &PROMPT.replace('❯', "!"),
        // A rule and text, no prompt mark.
        "──────────────\ntext\n──────────────",
    ] {
        assert_eq!(classify(screen), Showing::Unknown, "{screen:?}");
    }
}

/// A fake `rex` whose screen is `dir/screen`; `keys` are extra arms, for
/// what a key does to it.
fn rex(dir: &Path, screen: &str, keys: &str) -> RexCli {
    ok(std::fs::write(dir.join("screen"), screen));
    crate::test_rex::script(
        dir,
        &format!(
            "  capture*) cat '{}'; exit 0 ;;\n{keys}\n  send*) exit 0 ;;",
            dir.join("screen").display()
        ),
    )
}

/// The keys and text sent, in order.
fn sent(dir: &Path) -> Vec<String> {
    crate::test_rex::calls(dir)
        .lines()
        .filter(|l| l.starts_with("send"))
        .filter_map(|l| l.split_once("-b block:1 ").map(|(_, k)| k.to_owned()))
        .collect()
}

fn house(dir: &Path) -> Home {
    Home::new(dir.join("home"))
}

/// The test's hold on `block:1`.
fn held(dir: &Path) -> PaneLock {
    ok(PaneLock::take(&house(dir), &block())).unwrap_or_else(|| unreachable!("held"))
}

#[test]
fn a_line_is_typed_only_into_an_empty_prompt() {
    for (screen, busy) in [
        (PROMPT, None),
        (ANNOUNCEMENT, Some(Busy::Dialog)),
        (DRAFT, Some(Busy::Draft)),
        (CODEX_UPDATE, Some(Busy::Dialog)),
        (CODEX_UPDATE_WIDE, Some(Busy::Dialog)),
        ("$ ", Some(Busy::NoPrompt)),
    ] {
        let tmp = ok(tempfile::tempdir());
        let rex = rex(tmp.path(), screen, "");
        let typed = ok(type_line(&house(tmp.path()), &rex, &block(), "rebase it"));
        match busy {
            None => {
                assert!(matches!(typed, Typed::Entered { .. }), "{typed:?}");
                assert_eq!(sent(tmp.path()), ["rebase it", "enter"]);
            }
            Some(busy) => {
                assert_eq!(typed, Typed::Busy(busy));
                assert_eq!(sent(tmp.path()), [] as [String; 0]);
            }
        }
    }
}

#[test]
fn a_closed_pane_takes_nothing_and_a_refusal_is_an_error() {
    let tmp = ok(tempfile::tempdir());
    let home = house(tmp.path());
    let closed = crate::test_rex::script(tmp.path(), "  capture*) exit 3 ;;\n  *) exit 0 ;;");
    assert_eq!(
        ok(type_line(&home, &closed, &block(), "go")),
        Typed::Busy(Busy::Closed)
    );
    assert_eq!(sent(tmp.path()), [] as [String; 0]);
    let down = crate::test_rex::script(tmp.path(), "  capture*) exit 1 ;;\n  *) exit 0 ;;");
    assert!(type_line(&home, &down, &block(), "go").is_err());
}

#[test]
fn text_in_the_prompt_is_never_cleared_not_even_kitchns_own() {
    let line = "Order from the sous-chef: rebase it";
    let tmp = ok(tempfile::tempdir());
    let home = house(tmp.path());
    // A refused Enter leaves the line there.
    let refusing = rex(tmp.path(), PROMPT, "  *' enter') exit 1 ;;");
    assert!(type_line(&home, &refusing, &block(), line).is_err());
    assert_eq!(sent(tmp.path()), [line, "enter"]);
    for left in [line, "Order from the sous-chef: rebase"] {
        let left = PROMPT.replace("❯\u{a0}", &format!("❯\u{a0}{left}"));
        let tmp = ok(tempfile::tempdir());
        let rex = rex(tmp.path(), &left, "");
        assert_eq!(
            ok(type_line(&home, &rex, &block(), line)),
            Typed::Busy(Busy::Draft)
        );
        assert_eq!(sent(tmp.path()), [] as [String; 0]);
    }
}

#[test]
fn two_writers_never_mix_their_lines() {
    /// How long both writers have for all their lines.
    const LIMIT: Duration = Duration::from_secs(60);
    let tmp = ok(tempfile::tempdir());
    let home = house(tmp.path());
    // A text on its own in the prompt covers it until its Enter.
    let d = tmp.path().display().to_string();
    let draft = PROMPT.replace("❯\u{a0}", "❯\u{a0}typed");
    ok(std::fs::write(tmp.path().join("draft"), draft));
    ok(std::fs::write(tmp.path().join("prompt"), PROMPT));
    let rex = rex(
        tmp.path(),
        PROMPT,
        &format!(
            "  *' enter') cp '{d}/prompt' '{d}/screen'; exit 0 ;;\n  'send -s'*) cp '{d}/draft' '{d}/screen'; exit 0 ;;"
        ),
    );
    let began = Instant::now();
    std::thread::scope(|s| {
        for text in ["one", "two"] {
            let (home, rex) = (&home, &rex);
            s.spawn(move || {
                for _ in 0..3 {
                    // A writer the other kept out is told so and typed
                    // nothing: it comes back, as a queued line does.
                    let mut typed = ok(type_line(home, rex, &block(), text));
                    while typed == Typed::Busy(Busy::Writer) && began.elapsed() < LIMIT {
                        typed = ok(type_line(home, rex, &block(), text));
                    }
                    assert!(
                        matches!(typed, Typed::Entered { .. }),
                        "{text}, {:?} in: {typed:?}",
                        began.elapsed()
                    );
                }
            });
        }
    });
    let sent = sent(tmp.path());
    assert_eq!(sent.len(), 12, "{sent:?}");
    assert!(
        sent.chunks(2)
            .all(|c| matches!(c, [text, enter] if text != "enter" && enter == "enter")),
        "{sent:?}"
    );
}

/// A fake `rex` whose prompt shows the line typed until an Enter takes it;
/// `eats` is how many Enters it drops after each typed text, as Codex drops
/// the one that follows a burst of text at once.
fn agent(dir: &Path, eats: u32) -> RexCli {
    let d = dir.display().to_string();
    let draft = PROMPT.replace("❯\u{a0}", "❯\u{a0}Answer from Dana (Q1): 5000 cents");
    ok(std::fs::write(dir.join("draft"), draft));
    ok(std::fs::write(dir.join("prompt"), PROMPT));
    rex(
        dir,
        PROMPT,
        &format!(
            "  *' enter') n=$(cat '{d}/eats'); if [ \"$n\" -gt 0 ]; then echo $((n - 1)) > '{d}/eats'; else cp '{d}/prompt' '{d}/screen'; fi; exit 0 ;;\n  'send -s'*) cp '{d}/draft' '{d}/screen'; echo {eats} > '{d}/eats'; exit 0 ;;"
        ),
    )
}

const ANSWER: &str = "Answer from Dana (Q1): 5000 cents";

#[test]
fn an_enter_dropped_after_the_text_is_pressed_again() {
    for eats in [1, 3] {
        let tmp = ok(tempfile::tempdir());
        let rex = agent(tmp.path(), eats);
        let typed = ok(type_line(&house(tmp.path()), &rex, &block(), ANSWER));
        assert!(matches!(typed, Typed::Entered { .. }), "{typed:?}");
        let mut keys = vec![ANSWER.to_owned()];
        keys.extend((0..=eats).map(|_| "enter".to_owned()));
        assert_eq!(sent(tmp.path()), keys);
    }
}

#[test]
fn a_line_taken_by_its_first_enter_gets_no_other() {
    let tmp = ok(tempfile::tempdir());
    let rex = agent(tmp.path(), 0);
    let typed = ok(type_line(&house(tmp.path()), &rex, &block(), ANSWER));
    assert!(matches!(typed, Typed::Entered { .. }), "{typed:?}");
    assert_eq!(sent(tmp.path()), [ANSWER, "enter"]);
}

#[test]
fn a_line_never_taken_is_an_error_not_a_delivery() {
    let tmp = ok(tempfile::tempdir());
    let home = house(tmp.path());
    let rex = agent(tmp.path(), ENTERS);
    let Err(e) = type_line(&home, &rex, &block(), ANSWER) else {
        unreachable!("a line left in the prompt is not delivered");
    };
    assert_eq!(
        e.downcast_ref::<NotSent>(),
        Some(&NotSent::Held { enters: ENTERS }),
        "{e:#}"
    );
    assert!(e.to_string().starts_with("typed, not sent"), "{e:#}");
    let mut keys = vec![ANSWER.to_owned()];
    keys.extend((0..ENTERS).map(|_| "enter".to_owned()));
    assert_eq!(sent(tmp.path()), keys);
    // The line stays in the prompt: the next one waits for it.
    assert_eq!(
        ok(type_line(&home, &rex, &block(), "next")),
        Typed::Busy(Busy::Draft)
    );
}

#[test]
fn a_draft_edited_or_unreadable_after_the_enter_is_not_a_delivery() {
    let tmp = ok(tempfile::tempdir());
    let d = tmp.path().display().to_string();
    let edited = PROMPT.replace("❯\u{a0}", "❯\u{a0}5000 cents");
    ok(std::fs::write(tmp.path().join("edited"), edited));
    let rex = rex(
        tmp.path(),
        PROMPT,
        &format!("  *' enter') cp '{d}/edited' '{d}/screen'; exit 0 ;;"),
    );
    let Err(e) = type_line(&house(tmp.path()), &rex, &block(), ANSWER) else {
        unreachable!("an edited draft is not delivered");
    };
    assert_eq!(
        e.downcast_ref::<NotSent>(),
        Some(&NotSent::Changed),
        "{e:#}"
    );
    assert_eq!(sent(tmp.path()), [ANSWER, "enter"], "no Enter on an edit");
    // A look that fails once the line is typed.
    let tmp = ok(tempfile::tempdir());
    let rex = crate::test_rex::script(
        tmp.path(),
        &format!(
            "  capture*) [ -e '{d2}/typed' ] && exit 1; cat '{d2}/screen'; exit 0 ;;\n  'send -s'*) touch '{d2}/typed'; exit 0 ;;\n  send*) exit 0 ;;",
            d2 = tmp.path().display()
        ),
    );
    ok(std::fs::write(tmp.path().join("screen"), PROMPT));
    let Err(e) = type_line(&house(tmp.path()), &rex, &block(), ANSWER) else {
        unreachable!("a line not seen taken is not delivered");
    };
    assert_eq!(e.downcast_ref::<NotSent>(), Some(&NotSent::Unseen), "{e:#}");
}

/// [`PROMPT`] with a draft of `rows` rows between its rules, and the
/// draft's text.
fn long_draft(rows: usize) -> (String, String) {
    let words: Vec<String> = (0..rows).map(|n| format!("word{n}")).collect();
    let screen = PROMPT.replace("❯\u{a0}", &format!("❯\u{a0}{}", words.join("\n  ")));
    assert_ne!(screen, PROMPT);
    (screen, words.join(" "))
}

/// The rows of [`PROMPT`] from its bottom rule down.
const UNDER: usize = 3;

#[test]
fn a_draft_between_rules_however_long_is_never_sent_nor_typed_into() {
    for (rows, end) in [
        (BOX_LINES, NotSent::Held { enters: ENTERS }),
        (BOX_LINES + 1, NotSent::Held { enters: ENTERS }),
        // Its top rule in the first row read; above it; its mark above too.
        (LINES - UNDER - 1, NotSent::Held { enters: ENTERS }),
        (LINES - UNDER, NotSent::Held { enters: ENTERS }),
        (LINES - UNDER + 1, NotSent::Changed),
    ] {
        let (draft, text) = long_draft(rows);
        let tmp = ok(tempfile::tempdir());
        let home = house(tmp.path());
        let d = tmp.path().display().to_string();
        ok(std::fs::write(tmp.path().join("draft"), draft));
        let keys = format!("  'send -s'*) cp '{d}/draft' '{d}/screen'; exit 0 ;;");
        let rex = rex(tmp.path(), PROMPT, &keys);
        let Err(e) = type_line(&home, &rex, &block(), &text) else {
            unreachable!("{rows} rows: still in the prompt");
        };
        assert_eq!(e.downcast_ref::<NotSent>(), Some(&end), "{rows}: {e:#}");
        // As a draft the owner left there: nothing is typed into it, and
        // plain text settles it in one look.
        let before = sent(tmp.path());
        let looks = || {
            crate::test_rex::calls(tmp.path())
                .matches("capture")
                .count()
        };
        let looked = looks();
        assert_eq!(
            ok(type_line(&home, &rex, &block(), "next")),
            Typed::Busy(Busy::Draft),
            "{rows}"
        );
        assert_eq!(sent(tmp.path()), before, "{rows}");
        assert_eq!(looks(), looked + 1, "{rows}");
    }
}

#[test]
fn a_long_box_with_only_blank_rows_is_not_empty() {
    // Its mark read, and above the rows read.
    for rows in [BOX_LINES + 1, LINES] {
        let blank = PROMPT.replace("❯\u{a0}", &format!("❯\u{a0}{}", "\n".repeat(rows - 1)));
        let last: Vec<&str> = blank.lines().collect();
        let read = last[last.len().saturating_sub(LINES)..].join("\n");
        assert_eq!(classify(&read), Showing::Draft(String::new()), "{rows}");
    }
}

#[test]
fn much_output_around_rules_is_no_prompt() {
    let rule = "─".repeat(80);
    let status = "  Est. usage: $0.01";
    let indented = "  text\n".repeat(LINES);
    let flush = "text\n".repeat(BOX_LINES);
    let cut = |above: &str, below: &str| {
        let screen = format!("{above}{rule}\n{below}");
        let rows: Vec<&str> = screen.lines().collect();
        rows[rows.len().saturating_sub(LINES)..].join("\n")
    };
    for screen in [
        // Between two rules: no mark, or a shell's with its output under it.
        format!("{rule}\n{indented}{rule}\n{status}"),
        format!("{rule}\n❯ npm test\n{flush}{rule}\n{status}"),
        // Over one: marked by the agent, or fewer rows than are read.
        cut(&format!("{indented}⏺ Done.\n  text\n"), status),
        cut(&"  text\n".repeat(LINES - 3), status),
        // Something at the pane's edge below it: another prompt, or output.
        cut(
            &indented,
            "\n› Ask Codex to do anything\n\n  GPT-6-Sol high",
        ),
        cut(&indented, "• Done."),
    ] {
        assert_eq!(classify(&screen), Showing::Unknown, "{screen}");
    }
    // A dialog's keys under it: the dialog.
    let asked = cut(&indented, "  Enter to confirm · Esc to cancel");
    assert!(matches!(classify(&asked), Showing::Dialog(_)), "{asked}");
}

#[test]
fn a_shaded_prompt_under_long_output_and_a_rule_is_still_free() {
    // Read with its styles, which plain text does not settle.
    let tmp = ok(tempfile::tempdir());
    let above = format!("{}{}\n", "  text\n".repeat(LINES), "─".repeat(80));
    let rex = shaded::idle_under(tmp.path(), &above);
    assert_eq!(ok(showing(&rex, &block())), Some(Showing::Prompt));
}

#[test]
fn a_pane_that_closes_after_its_enter_is_not_a_delivery() {
    let tmp = ok(tempfile::tempdir());
    let d = tmp.path().display().to_string();
    let rex = crate::test_rex::script(
        tmp.path(),
        &format!(
            "  capture*) [ -e '{d}/gone' ] && exit 3; cat '{d}/screen'; exit 0 ;;\n  *' enter') touch '{d}/gone'; exit 0 ;;\n  send*) exit 0 ;;"
        ),
    );
    ok(std::fs::write(tmp.path().join("screen"), PROMPT));
    let Err(e) = type_line(&house(tmp.path()), &rex, &block(), "go") else {
        unreachable!("a line whose pane closed is not delivered");
    };
    assert_eq!(e.downcast_ref::<NotSent>(), Some(&NotSent::Closed), "{e:#}");
}

#[test]
fn a_prompt_holds_its_line_however_it_wraps_it_and_only_all_of_it() {
    let text = "Answer from Dana (Q1): 5000 cents";
    assert!(holds(text, text));
    assert!(holds("Answer from Da na (Q1): 5000 cents", text));
    assert!(holds("Answer from Dana (Q1): 5000 cents\n", text));
    assert!(!holds("(Q1): 5000 cents", text));
    assert!(!holds("", text));
    assert!(!holds("someone else's draft", text));
}

#[test]
fn a_pane_another_kitchn_types_into_is_busy_and_another_pane_is_not() {
    let tmp = ok(tempfile::tempdir());
    let home = house(tmp.path());
    let rex = rex(tmp.path(), PROMPT, "");
    let other = ok(PaneLock::take(&home, &block()));
    assert!(other.is_some());
    assert_eq!(
        ok(type_line(&home, &rex, &block(), "go")),
        Typed::Busy(Busy::Writer)
    );
    assert_eq!(sent(tmp.path()), [] as [String; 0]);
    let next = ok(BlockId::new("block:2"));
    assert!(ok(PaneLock::take(&home, &next)).is_some());
    drop(other);
    let typed = ok(type_line(&home, &rex, &block(), "go"));
    assert!(matches!(typed, Typed::Entered { .. }), "{typed:?}");
}

#[test]
fn settling_answers_the_resume_question_with_the_full_session() {
    let tmp = ok(tempfile::tempdir());
    let d = tmp.path().display().to_string();
    let full = RESUME
        .replace(" ❯ Resume from", "   Resume from")
        .replace("   Resume full", " ❯ Resume full");
    ok(std::fs::write(tmp.path().join("full"), full));
    ok(std::fs::write(tmp.path().join("prompt"), PROMPT));
    let rex = rex(
        tmp.path(),
        RESUME,
        &format!(
            "  *' down') cp '{d}/full' '{d}/screen'; exit 0 ;;\n  *' enter') cp '{d}/prompt' '{d}/screen'; exit 0 ;;"
        ),
    );
    assert_eq!(
        ok(settle(
            &held(tmp.path()),
            &rex,
            &block(),
            Duration::from_secs(30)
        )),
        Look::Free
    );
    assert_eq!(sent(tmp.path()), ["down", "enter"]);
}

#[test]
fn settling_waits_out_a_prompt_drawn_before_the_resume_question() {
    let tmp = ok(tempfile::tempdir());
    let d = tmp.path().display().to_string();
    let full = RESUME
        .replace(" ❯ Resume from", "   Resume from")
        .replace("   Resume full", " ❯ Resume full");
    for (name, text) in [("asked", RESUME), ("full", &full), ("prompt", PROMPT)] {
        ok(std::fs::write(tmp.path().join(name), text));
    }
    ok(std::fs::write(tmp.path().join("screen"), PROMPT));
    // The question takes the prompt's place after a few looks at it.
    let rex = crate::test_rex::script(
        tmp.path(),
        &format!(
            "  capture*) cat '{d}/screen'; echo >> '{d}/looks'; [ $(wc -l < '{d}/looks') -ne 3 ] || cp '{d}/asked' '{d}/screen'; exit 0 ;;\n  *' down') cp '{d}/full' '{d}/screen'; exit 0 ;;\n  *' enter') cp '{d}/prompt' '{d}/screen'; exit 0 ;;"
        ),
    );
    assert_eq!(
        ok(settle(
            &held(tmp.path()),
            &rex,
            &block(),
            Duration::from_secs(30)
        )),
        Look::Free
    );
    assert_eq!(sent(tmp.path()), ["down", "enter"]);
}

#[test]
fn settling_presses_nothing_in_any_other_dialog() {
    for screen in [TRUST, PERMISSION, ANNOUNCEMENT] {
        let tmp = ok(tempfile::tempdir());
        let rex = rex(tmp.path(), screen, "");
        assert_eq!(
            ok(settle(&held(tmp.path()), &rex, &block(), Duration::ZERO)),
            Look::Busy(Busy::Dialog)
        );
        assert_eq!(sent(tmp.path()), [] as [String; 0]);
    }
}

#[test]
fn a_trust_question_names_the_folder_its_yes_trusts() {
    for (screen, folder, yes_selected) in [
        (TRUST, "/tmp/acme", false),
        // Wrapped, and never the worktree it was opened from.
        (
            TRUST_WORKTREE,
            "/work/clients of mine/acme/storefront",
            false,
        ),
        (CODEX_TRUST, "/work/repo", true),
        (
            CODEX_TRUST_WORKTREE,
            "/work/clients of mine/acme/storefront",
            true,
        ),
    ] {
        let asked = trust_asked(screen).unwrap_or_else(|| unreachable!("{screen}"));
        let readings = asked.readings();
        assert!(readings.iter().any(|r| r == folder), "{asked:?}");
        assert_eq!(asked.yes_selected, yes_selected, "{screen}");
        assert!(
            !readings.iter().any(|r| r.contains("worktrees")),
            "{readings:?}"
        );
    }
    let yes = TRUST
        .replace(" ❯ No, exit", "   No, exit")
        .replace("   Yes, I trust", " ❯ Yes, I trust");
    assert!(trust_asked(&yes).is_some_and(|a| a.yes_selected));
}

#[test]
fn only_the_trust_question_at_the_bottom_is_read() {
    for screen in [
        PROMPT,
        RESUME,
        PERMISSION,
        CODEX_APPROVAL,
        ANNOUNCEMENT,
        &format!("{TRUST}\n{PROMPT}"),
        &format!("{TRUST}\n{PERMISSION}"),
        &format!("⏺ It asked: Trust this folder?\n  Yes, I trust this folder\n{PROMPT}"),
    ] {
        assert_eq!(trust_asked(screen), None, "{screen}");
    }
}

#[test]
fn a_path_s_spaces_are_kept_and_only_its_line_breaks_are_read_both_ways() {
    let readings = |path: &str| {
        trust_asked(&TRUST.replace("/tmp/acme", path)).map_or_else(Vec::new, |a| a.readings())
    };
    assert_eq!(readings("/tmp/a b"), ["/tmp/a b"]);
    assert_eq!(readings("/tmp/ab"), ["/tmp/ab"]);
    assert_eq!(readings("│ /tmp/a  b"), ["/tmp/a  b"]);
    assert_eq!(readings("│ /tmp/a\n │ b"), ["/tmp/ab", "/tmp/a b"]);
    assert!(readings(&["/x"; 8].join("\n ")).is_empty(), "too many");
}
