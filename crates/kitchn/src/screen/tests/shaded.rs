//! The prompt drawn as a shaded band: Codex's, on a terminal that tells it
//! its background colour.

use super::*;

/// Captured from Codex 0.177.4 in Rex: idle, a sent message above it.
const SHADED: &str = include_str!("../../../tests/fixtures/screens/codex-prompt-shaded.txt");
/// The same screen with its styles.
const SHADED_VT: &str = include_str!("../../../tests/fixtures/screens/codex-prompt-shaded.vt");

/// The background Codex drew its prompt on there.
const BAND: &str = "48;2;65;69;76";
/// The mark and the dim placeholder, as drawn there.
const EMPTY: &str = "\u{1b}[1m›\u{1b}[22m \u{1b}[2mAsk Codex to do anything";
const STATUS: &str = "  GPT-6-Sol high · /work/acme\n  ← for agents · ? for shortcuts";

/// `lines`, each across the pane on the background `on`.
fn band(on: &str, lines: &[&str]) -> String {
    let row = |l: &&str| format!("\u{1b}[0m\u{1b}[{on}m{l}{:20}\u{1b}[0m\n", "");
    lines.iter().map(row).collect::<Vec<_>>().concat()
}

/// A screen whose prompt, on `on`, holds `lines`; with a message sent
/// earlier above it, on its own band.
fn prompt_on(on: &str, lines: &[&str]) -> String {
    let sent = band("48;2;74;77;84", &["", "› Add the total", ""]);
    let inside = [&[""], lines, &[""]].concat();
    format!("{sent}\n• Done.\n\n{}{STATUS}\n", band(on, &inside))
}

/// What `vt`, a screen with its styles, shows.
fn styled(vt: &str) -> Showing {
    super::super::classify(&rows::styled(vt, LINES))
}

/// `vt`, with no codes but styles, as Rex gives it without them.
fn unstyled(vt: &str) -> String {
    let mut text = String::new();
    let mut rest = vt;
    while let Some((before, code)) = rest.split_once('\u{1b}') {
        text.push_str(before);
        rest = code.split_once('m').map_or("", |(_, after)| after);
    }
    text + rest
}

/// Puts `vt` on the fake pane's screen as `name`, with and without styles.
fn put(dir: &Path, name: &str, vt: &str) {
    ok(std::fs::write(dir.join(format!("{name}.vt")), vt));
    ok(std::fs::write(dir.join(name), unstyled(vt)));
}

/// A fake `rex` that shows `vt`; `keys` are extra arms, and `show NAME` in
/// them puts another screen of [`put`] in its place.
fn shows(dir: &Path, vt: &str, keys: &str) -> RexCli {
    put(dir, "screen", vt);
    let d = dir.display();
    crate::test_rex::script(
        dir,
        &format!(
            "  capture*vt) cat '{d}/screen.vt'; exit 0 ;;\n  capture*) cat '{d}/screen'; exit 0 ;;\n{keys}\n  send*) exit 0 ;;"
        ),
    )
}

/// A fake `rex` that shows an empty shaded prompt under `above`.
pub(super) fn idle_under(dir: &Path, above: &str) -> RexCli {
    let prompt = band(BAND, &["", EMPTY, ""]);
    shows(dir, &format!("{above}{prompt}{STATUS}\n"), "")
}

/// The shell command that puts the screen `name` on the fake pane.
fn show(dir: &Path, name: &str) -> String {
    let d = dir.display();
    format!("cp '{d}/{name}' '{d}/screen'; cp '{d}/{name}.vt' '{d}/screen.vt'")
}

/// How many times the pane was read.
fn looks(dir: &Path) -> usize {
    crate::test_rex::calls(dir).matches("capture").count()
}

#[test]
fn a_captured_shaded_prompt_is_free_and_takes_a_second_look_the_ruled_none() {
    let tmp = ok(tempfile::tempdir());
    let rex = shows(tmp.path(), SHADED_VT, "");
    // As captured, not worked out from the other.
    ok(std::fs::write(tmp.path().join("screen"), SHADED));
    assert_eq!(ok(showing(&rex, &block())), Some(Showing::Prompt));
    assert_eq!(looks(tmp.path()), 2);
    // Its plain text alone does not tell it from a sent message.
    assert_eq!(classify(SHADED), Showing::Unknown);

    for (screen, shown) in [
        (PROMPT, Showing::Prompt),
        (DRAFT, Showing::Draft("half typed line".into())),
        (ANNOUNCEMENT, Showing::Dialog(Kind::Card)),
        ("$ ", Showing::Unknown),
    ] {
        let tmp = ok(tempfile::tempdir());
        let rex = shows(tmp.path(), screen, "");
        assert_eq!(ok(showing(&rex, &block())), Some(shown));
        assert_eq!(looks(tmp.path()), 1, "{screen}");
    }
}

#[test]
fn a_shaded_prompt_is_known_on_any_background_and_with_either_mark() {
    for on in ["48;2;240;240;242", "48;5;254", "48;5;236", "47", "100"] {
        assert_eq!(styled(&prompt_on(on, &[EMPTY])), Showing::Prompt, "{on}");
        for empty in ["›", "❯\u{a0}"] {
            assert_eq!(styled(&prompt_on(on, &[empty])), Showing::Prompt, "{on}");
        }
        assert_eq!(
            styled(&prompt_on(on, &["❯\u{a0}half typed"])),
            Showing::Draft("half typed".into()),
            "{on}"
        );
    }
}

#[test]
fn unsent_text_in_a_shaded_prompt_is_a_draft_over_all_its_lines() {
    for (lines, text) in [
        (&["› half typed"][..], "half typed"),
        // Not dim: someone typed it.
        (&["› Ask Codex to do anything"], "Ask Codex to do anything"),
        // Dim, and no placeholder kitchn knows.
        (&["› \u{1b}[2mTry a review"], "Try a review"),
        (
            &["› first line", "", "  third line"],
            "first line third line",
        ),
        (&["› ", "  second line"], "second line"),
        // Over a dialog's own keys, only the box says what it is.
        (&["› press", "  esc to cancel"], "press esc to cancel"),
        // Dots no agent drew.
        (&["› ⠁"], "⠁"),
    ] {
        let vt = prompt_on(BAND, lines);
        assert_eq!(styled(&vt), Showing::Draft(text.into()), "{lines:?}");
        let tmp = ok(tempfile::tempdir());
        let rex = shows(tmp.path(), &vt, "");
        assert_eq!(
            ok(type_line(&house(tmp.path()), &rex, &block(), "go")),
            Typed::Busy(Busy::Draft),
            "{lines:?}"
        );
        assert_eq!(sent(tmp.path()), [] as [String; 0]);
    }
    let long: Vec<String> = (0..60).map(|n| format!("  line {n}")).collect();
    let lines: Vec<&str> = std::iter::once("› start")
        .chain(long.iter().map(String::as_str))
        .collect();
    assert!(
        matches!(styled(&prompt_on(BAND, &lines)), Showing::Draft(t) if t.ends_with("line 59"))
    );
}

#[test]
fn the_dots_codex_draws_over_its_box_as_it_starts_are_not_text() {
    // As captured, within 20 seconds of its start.
    let dots = "   \u{1b}[38;2;103;106;112m⢀\u{1b}[39m    \u{1b}[38;2;149;151;155m⠁\u{1b}[39m";
    let after = format!("{EMPTY}\u{1b}[22m{dots}");
    // One next to the mark, where its blank was.
    let beside = after.replacen("\u{1b}[22m ", "\u{1b}[22;38;2;134;137;141m⠁\u{1b}[39m", 1);
    assert_ne!(beside, after);
    for row in [after, beside] {
        let vt = prompt_on(BAND, &[EMPTY]).replace(
            &band(BAND, &["", EMPTY, ""]),
            &band(BAND, &[dots, &row, dots]),
        );
        assert!(vt.contains(&row));
        let tmp = ok(tempfile::tempdir());
        let rex = shows(tmp.path(), &vt, "");
        assert_eq!(
            ok(showing(&rex, &block())),
            Some(Showing::Prompt),
            "{row:?}"
        );
    }
}

#[test]
fn a_dialog_with_a_shaded_box_on_the_screen_is_the_dialog() {
    let prompt = prompt_on(BAND, &[EMPTY]);
    // Codex's shortcuts, over a prompt still drawn: its keys stand under it.
    let help = prompt.replace("  ← for agents · ? for shortcuts", "  ? / esc close");
    assert_ne!(help, prompt);
    let message = band(BAND, &["", "› Add the total", ""]);
    for (vt, kind) in [
        (help, Kind::Card),
        (format!("{message}\n{CODEX_APPROVAL}"), Kind::Permission),
        (format!("{prompt}\n{CODEX_APPROVAL}"), Kind::Permission),
        (format!("{message}\n{CODEX_TRUST}"), Kind::Trust),
        (format!("{message}\n{CODEX_UPDATE}"), Kind::Update),
    ] {
        let tmp = ok(tempfile::tempdir());
        let rex = shows(tmp.path(), &vt, "");
        assert_eq!(
            ok(showing(&rex, &block())),
            Some(Showing::Dialog(kind)),
            "{vt}"
        );
        assert_eq!(
            ok(type_line(&house(tmp.path()), &rex, &block(), "go")),
            Typed::Busy(Busy::Dialog)
        );
        assert_eq!(sent(tmp.path()), [] as [String; 0]);
    }
}

#[test]
fn a_shaded_band_that_is_no_prompt_stays_unknown() {
    let boxed = |lines: &[&str]| band(BAND, lines);
    let nine = "  status\n".repeat(BELOW_PROMPT + 1);
    for vt in [
        // A message sent earlier, nothing or a blank row under it.
        boxed(&["", "› Add the total", ""]),
        format!("{}\n• Working (3s)\n", boxed(&["", "› Add the total", ""])),
        // A mark with no background behind it.
        format!("\n› \n\n{STATUS}"),
        // No blank row above or below the mark's, or no mark.
        format!("{}{STATUS}", boxed(&["› ", ""])),
        format!("{}{STATUS}", boxed(&["", "› "])),
        format!("{}{STATUS}", boxed(&["› "])),
        format!("{}{STATUS}", boxed(&["", "Add the total", ""])),
        format!("{}{STATUS}", boxed(&["", "›Add", ""])),
        // Shell mode: a line would run as a command.
        format!("{}{STATUS}", boxed(&["", "! ", ""])),
        // A row on another background is not the box's.
        format!(
            "{}{}{STATUS}",
            boxed(&["", "› "]),
            band("48;2;1;2;3", &[""])
        ),
        format!("{}{nine}", boxed(&["", "› ", ""])),
    ] {
        let vt = format!("• Done.\n\n{vt}");
        assert_eq!(styled(&vt), Showing::Unknown, "{vt}");
    }
}

/// A shaded prompt alone on the screen whose draft takes `rows` rows, with
/// the blank rows of its box and one status line; and the draft's text.
fn long_draft(rows: usize) -> (String, String) {
    let lines: Vec<String> = (0..rows - 3)
        .map(|n| format!("{} word{n}", if n == 0 { "›" } else { " " }))
        .collect();
    let inside: Vec<&str> = std::iter::once("")
        .chain(lines.iter().map(String::as_str))
        .chain([""])
        .collect();
    let text: Vec<String> = (0..rows - 3).map(|n| format!("word{n}")).collect();
    (
        format!("{}  GPT-6-Sol high · /work/acme\n", band(BAND, &inside)),
        text.join(" "),
    )
}

#[test]
fn a_draft_as_long_as_what_is_read_or_longer_is_never_sent_nor_empty() {
    // Whole; its blank row cut; its mark cut too.
    for (rows, end) in [
        (LINES, NotSent::Held { enters: ENTERS }),
        (LINES + 1, NotSent::Held { enters: ENTERS }),
        (LINES + 2, NotSent::Changed),
    ] {
        let (vt, text) = long_draft(rows);
        assert_eq!(vt.lines().count(), rows);
        let tmp = ok(tempfile::tempdir());
        put(tmp.path(), "draft", &vt);
        let keys = format!("  'send -s'*) {}; exit 0 ;;", show(tmp.path(), "draft"));
        let rex = shows(tmp.path(), &prompt_on(BAND, &[EMPTY]), &keys);
        let Err(e) = type_line(&house(tmp.path()), &rex, &block(), &text) else {
            unreachable!("{rows} rows: still in the prompt");
        };
        assert_eq!(e.downcast_ref::<NotSent>(), Some(&end), "{rows}: {e:#}");
        assert!(
            matches!(ok(showing(&rex, &block())), Some(Showing::Draft(_))),
            "{rows}"
        );
    }
    // Only its blank last lines are read: still not empty.
    let blank = format!("{}  status\n", band(BAND, &[""; LINES]));
    assert_eq!(styled(&blank), Showing::Draft(String::new()));
}

#[test]
fn a_line_still_in_a_shaded_prompt_is_not_sent() {
    let long = "Answer from Dana (Q1): 5000 cents, and say so in the test's name";
    for (text, lines) in [
        (ANSWER, vec!["› Answer from Dana (Q1): 5000 cents"]),
        // The Enter Codex took as a new line.
        (ANSWER, vec!["› Answer from Dana (Q1): 5000 cents", "  "]),
        (
            long,
            vec![
                "› Answer from Dana (Q1): 5000",
                "  cents, and say so in the te",
                "  st's name",
            ],
        ),
        (
            "Answer: one\n\npress esc to cancel",
            vec!["› Answer: one", "", "  press esc to cancel"],
        ),
    ] {
        let tmp = ok(tempfile::tempdir());
        put(tmp.path(), "draft", &prompt_on(BAND, &lines));
        let keys = format!("  'send -s'*) {}; exit 0 ;;", show(tmp.path(), "draft"));
        let rex = shows(tmp.path(), &prompt_on(BAND, &[EMPTY]), &keys);
        let Err(e) = type_line(&house(tmp.path()), &rex, &block(), text) else {
            unreachable!("{text:?} is still in the prompt");
        };
        assert_eq!(
            e.downcast_ref::<NotSent>(),
            Some(&NotSent::Held { enters: ENTERS }),
            "{text:?}: {e:#}"
        );
    }
}

#[test]
fn a_line_taken_from_a_shaded_prompt_is_sent_with_one_enter() {
    let tmp = ok(tempfile::tempdir());
    put(
        tmp.path(),
        "draft",
        &prompt_on(BAND, &[&format!("› {ANSWER}")]),
    );
    // Sent, the line stands above the empty prompt with the same mark.
    let taken = prompt_on(BAND, &[EMPTY]).replace("Add the total", ANSWER);
    put(tmp.path(), "taken", &taken);
    let keys = format!(
        "  *' enter') {}; exit 0 ;;\n  'send -s'*) {}; exit 0 ;;",
        show(tmp.path(), "taken"),
        show(tmp.path(), "draft")
    );
    let rex = shows(tmp.path(), &prompt_on(BAND, &[EMPTY]), &keys);
    let typed = ok(type_line(&house(tmp.path()), &rex, &block(), ANSWER));
    assert!(matches!(typed, Typed::Entered { .. }), "{typed:?}");
    assert_eq!(sent(tmp.path()), [ANSWER, "enter"]);
}

#[test]
fn a_pane_closed_or_refused_at_the_second_look_is_never_free() {
    for (exit, closed) in [(3, true), (1, false)] {
        let tmp = ok(tempfile::tempdir());
        ok(std::fs::write(tmp.path().join("screen"), SHADED));
        let d = tmp.path().display();
        let rex = crate::test_rex::script(
            tmp.path(),
            &format!("  capture*vt) exit {exit} ;;\n  capture*) cat '{d}/screen'; exit 0 ;;"),
        );
        match showing(&rex, &block()) {
            Ok(shown) => assert!(closed && shown.is_none(), "{shown:?}"),
            Err(e) => assert!(!closed, "{e}"),
        }
    }
}
