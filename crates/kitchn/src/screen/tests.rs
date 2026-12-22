use std::path::Path;

use super::*;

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
const ANNOUNCEMENT: &str = include_str!("../../tests/fixtures/screens/claude-announcement.txt");
/// Written in the trust prompt's layout, with the text of Claude Code's own
/// resume question.
const RESUME: &str = include_str!("../../tests/fixtures/screens/claude-resume.txt");
/// Captured from Codex 0.177: idle, its placeholder in the prompt.
const CODEX: &str = include_str!("../../tests/fixtures/screens/codex-prompt.txt");
/// Captured: Codex's update menu.
const CODEX_UPDATE: &str = include_str!("../../tests/fixtures/screens/codex-update.txt");
const PERMISSION: &str = include_str!("../../tests/fixtures/dialogs/claude-permission.txt");
const QUESTION: &str = include_str!("../../tests/fixtures/dialogs/claude-question.txt");
const CODEX_APPROVAL: &str = include_str!("../../tests/fixtures/dialogs/codex-approval.txt");
const CODEX_CENTER: &str =
    include_str!("../../../kitchn-core/tests/fixtures/screens/codex-command-center.txt");

fn ok<T, E: std::fmt::Display>(r: std::result::Result<T, E>) -> T {
    r.unwrap_or_else(|e| unreachable!("{e}"))
}

fn block() -> BlockId {
    ok(BlockId::new("block:1"))
}

#[test]
fn an_empty_prompt_is_free_idle_or_mid_turn() {
    for (name, screen) in [("idle", PROMPT), ("mid-turn", QUEUED), ("codex", CODEX)] {
        assert_eq!(classify(screen), Showing::Prompt, "{name}");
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
        (TRUST, Kind::Other),
        (CODEX_UPDATE, Kind::Question),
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
        for (current, kind) in [(TRUST, Kind::Other), (ANNOUNCEMENT, Kind::Card)] {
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
        ok(settle(&rex, &block(), Duration::from_secs(30))),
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
        ok(settle(&rex, &block(), Duration::from_secs(30))),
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
            ok(settle(&rex, &block(), Duration::ZERO)),
            Look::Busy(Busy::Dialog)
        );
        assert!(sent(tmp.path()).is_empty());
    }
}
