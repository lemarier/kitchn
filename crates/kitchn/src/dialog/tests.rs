use super::*;

/// Captured from Claude Code 2.1 in a scratch pane: one question.
const CLAUDE: &str = include_str!("../../tests/fixtures/dialogs/claude-question.txt");
/// Captured: the first of two questions, with Claude's tabs.
const CLAUDE_TWO: &str = include_str!("../../tests/fixtures/dialogs/claude-two-questions.txt");
/// Captured: the second question, the first answered.
const CLAUDE_SECOND: &str = include_str!("../../tests/fixtures/dialogs/claude-second-question.txt");
/// Captured: the review before the answers are sent.
const CLAUDE_SUBMIT: &str = include_str!("../../tests/fixtures/dialogs/claude-submit.txt");
/// Written in the layout of Codex's prompts: its approval prompt.
const CODEX: &str = include_str!("../../tests/fixtures/dialogs/codex-approval.txt");
/// Captured from Claude Code 2.1: a permission prompt for a command.
const CLAUDE_PERMISSION: &str = include_str!("../../tests/fixtures/dialogs/claude-permission.txt");
/// Captured: Codex's folder-trust prompt.
const CODEX_TRUST: &str =
    include_str!("../../../kitchn-core/tests/fixtures/screens/codex-trust.txt");

fn parsed(screen: &str) -> Dialog {
    parse(screen).unwrap_or_else(|| unreachable!("no dialog in:\n{screen}"))
}

fn choice(n: u32, label: &str) -> Choice {
    Choice {
        n,
        label: label.into(),
        kind: ChoiceKind::Pick,
    }
}

fn free(n: u32) -> Choice {
    Choice {
        n,
        label: "Type something else".into(),
        kind: ChoiceKind::Free,
    }
}

#[test]
fn claudes_question_dialog_is_read_with_its_options_and_free_field() {
    assert_eq!(
        parsed(CLAUDE),
        Dialog {
            question: "Which colour should the acme widget use?".into(),
            choices: vec![
                choice(1, "red"),
                choice(2, "green"),
                choice(3, "blue"),
                free(4)
            ],
            prompt: Prompt::Question,
        }
    );
    assert_eq!(parsed(CLAUDE).offered(), ["red", "green", "blue"]);
}

#[test]
fn each_tab_of_a_several_question_dialog_is_its_own_dialog() {
    let first = parsed(CLAUDE_TWO);
    assert_eq!(first.question, "Which base branch?");
    assert_eq!(
        first.choices,
        [choice(1, "main"), choice(2, "release"), free(3)]
    );
    let second = parsed(CLAUDE_SECOND);
    assert_eq!(second.question, "Run the e2e tests?");
    assert_eq!(second.choices, [choice(1, "yes"), choice(2, "no"), free(3)]);
    assert_ne!(first.key(), second.key());
    let submit = parsed(CLAUDE_SUBMIT);
    assert_eq!(submit.question, "Base: acme-next Tests: yes");
    assert_eq!(
        submit.choices,
        [choice(1, "Submit answers"), choice(2, "Cancel")]
    );
}

#[test]
fn codexs_approval_prompt_is_read_with_its_command() {
    let d = parsed(CODEX);
    assert_eq!(
        d.question,
        "Would you like to run the following command? Reason: write outside the workspace $ touch /tmp/acme/outside.txt"
    );
    assert_eq!(
        d.choices,
        [
            choice(1, "Yes, proceed (y)"),
            Choice {
                kind: ChoiceKind::Lasting,
                ..choice(
                    2,
                    "Yes, and don't ask again for commands that start with `touch` (p)",
                )
            },
            choice(3, "No, and tell Codex what to do differently (esc)"),
        ]
    );
}

#[test]
fn screens_without_a_question_dialog_give_none() {
    // The trust prompt is the held-pane incident's.
    assert_eq!(parse(CODEX_TRUST), None);
    assert_eq!(parse(""), None);
    // A numbered list in the conversation, the prompt below it.
    let chat = "⏺ Next steps:\n  1. build\n  2. test\n\n❯ \n  ⏵⏵ auto mode on (shift+tab to cycle)";
    assert_eq!(parse(chat), None);
    // A footer but numbers out of order: not an agent's dialog.
    let gapped = "  Pick one?\n  1. a\n  3. c\n\n  enter to select · esc to cancel";
    assert_eq!(parse(gapped), None);
    // Options with no question above them.
    let bare = "  1. a\n  2. b\n\n  enter to select · esc to cancel";
    assert_eq!(parse(bare), None);
}

#[test]
fn a_dialogs_text_is_redacted_and_bounded() {
    // Built here, so no token-shaped literal sits in the source.
    let secret = ["ghp", &"a1".repeat(16)].join("_");
    let screen = format!(
        "  Ask · Token\n\n  Use token={secret} for the acme push?\n  ❯ 1. {}\n    2. no\n\n  enter to select · esc to cancel",
        "y".repeat(300)
    );
    let d = parsed(&screen);
    assert_eq!(d.question, "Use token=[redacted] for the acme push?");
    let long = d
        .choices
        .first()
        .map(|c| c.label.clone())
        .unwrap_or_default();
    assert_eq!(long.chars().count(), MAX_OPTION);
    assert!(long.ends_with('…'));
}

#[test]
fn an_answer_is_planned_by_label_number_or_free_text() {
    let d = parsed(CLAUDE);
    let select = |n, then: Option<&str>| Plan::Select {
        n,
        then: then.map(str::to_owned),
    };
    let ok = |a: &str| d.plan(a).map_err(|e| e.to_string());
    assert_eq!(ok("green"), Ok(select(2, None)));
    assert_eq!(ok("  GREEN "), Ok(select(2, None)));
    assert_eq!(ok("2"), Ok(select(2, None)));
    assert_eq!(
        ok("2: and use the darker shade"),
        Ok(select(2, Some("and use the darker shade")))
    );
    assert_eq!(
        ok("blue - then rerun the checks"),
        Ok(select(3, Some("then rerun the checks")))
    );
    // Free text goes into the dialog's field, by number or by itself.
    let write = |text: &str| Plan::Write {
        n: 4,
        text: text.into(),
    };
    assert_eq!(ok("4 acme teal"), Ok(write("acme teal")));
    assert_eq!(ok("acme teal"), Ok(write("acme teal")));
    // "greenish" is not "green".
    assert_eq!(ok("greenish"), Ok(write("greenish")));
}

#[test]
fn an_answer_the_dialog_cannot_take_is_refused() {
    let claude = parsed(CLAUDE);
    let err = |d: &Dialog, a: &str| d.plan(a).map_err(|e| e.to_string()).err();
    assert_eq!(
        err(&claude, "7"),
        Some(
            "the dialog has no option 7: 1) red · 2) green · 3) blue · 4) Type something else"
                .into()
        )
    );
    assert_eq!(
        err(&claude, "4"),
        Some("option 4 takes text: answer \"4 <text>\"".into())
    );
    // Codex's prompt has no free field: an unknown answer names nothing.
    let codex = parsed(CODEX);
    assert!(
        err(&codex, "maybe later").is_some_and(|e| e.starts_with("\"maybe later\" names none")),
        "{:?}",
        err(&codex, "maybe later")
    );
    assert_eq!(
        codex.plan("3 use a temp dir inside the repo").ok(),
        Some(Plan::Select {
            n: 3,
            then: Some("use a temp dir inside the repo".into())
        })
    );
}

/// A house with the open cook `acme-c1` in `block:1`, running `agent`.
fn house(dir: &std::path::Path, agent: &str) -> (Home, TaskMeta) {
    let home = Home::new(dir.join("home"));
    let meta: TaskMeta = serde_json::from_value(serde_json::json!({
        "id": "acme-c1", "role": "cook", "repo": "acme/app", "root": "/r/app",
        "agent": agent, "block": "block:1"
    }))
    .unwrap_or_else(|e| unreachable!("{e}"));
    home.save(&meta).unwrap_or_else(|e| unreachable!("{e}"));
    (home, meta)
}

#[test]
fn a_dialog_is_filed_once_as_the_workers_question() {
    let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
    let (home, meta) = house(tmp.path(), "claude");
    let dialog = parsed(CLAUDE);
    let filed = file(&home, &meta.id, &dialog, "answer: Which colour?")
        .unwrap_or_else(|e| unreachable!("{e}"));
    let (after, q) = filed.unwrap_or_else(|| unreachable!("not filed"));
    assert_eq!(q.n, 1);
    assert_eq!(q.text, "Which colour should the acme widget use?");
    assert_eq!(q.options, ["red", "green", "blue"]);
    assert_eq!(q.action, Some(AskAction::Decision));
    assert!(after.extra_str("question_at").is_some(), "the cook waits");
    assert_eq!(
        Filed::of(&after),
        Some(Filed {
            q: 1,
            key: dialog.key(),
            seen: "answer: Which colour?".into(),
            prompt: Prompt::Question,
            announced: false,
        })
    );
    assert!(relayed(&home, &after));
    // The same dialog, at any later look and whatever Rex says: nothing new.
    for said in ["answer: Which colour?", "", "other"] {
        let again = file(&home, &meta.id, &dialog, said).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(again.is_none(), "{said:?}");
    }
    assert_eq!(kitchn_core::questions(&home, &meta.id).len(), 1);
    // The next tab of the dialog is a new question.
    let next =
        file(&home, &meta.id, &parsed(CLAUDE_SECOND), "x").unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(next.map(|(_, q)| q.n), Some(2));
}

#[test]
fn only_a_covered_worker_blocked_at_a_prompt_is_relayed() {
    let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
    let (_, claude) = house(tmp.path(), "claude");
    let (_, codex) = house(&tmp.path().join("x"), "codex");
    let look = |status: &str| Observation {
        state: TaskState::Working,
        cause: Cause::RexStatus(status.into()),
        result: kitchn_core::Mark::Missing,
    };
    let blocked = |k: &str| TaskState::Blocked(k.into());
    let question = Some(Prompt::Question);
    let permission = Some(Prompt::Permission);
    assert_eq!(
        relays(&claude, &look("blocked"), &blocked("question")),
        question
    );
    // A cook idle after kitchn ask is blocked:question too, by its record.
    assert_eq!(relays(&claude, &look("idle"), &blocked("question")), None);
    assert_eq!(
        relays(&claude, &look("blocked"), &blocked("permission")),
        permission
    );
    assert_eq!(
        relays(&codex, &look("blocked"), &blocked("permission")),
        permission
    );
    assert_eq!(
        relays(&codex, &look("blocked"), &blocked("input")),
        question
    );
    // The trust prompt is the held-pane incident's.
    assert_eq!(relays(&codex, &look("blocked"), &blocked("trust")), None);
    assert_eq!(relays(&claude, &look("blocked"), &blocked("input")), None);
    assert_eq!(relays(&claude, &look("working"), &TaskState::Working), None);
    let mut inspector = claude.clone();
    inspector.role = kitchn_core::Role::Inspector;
    assert_eq!(
        relays(&inspector, &look("blocked"), &blocked("question")),
        None
    );
}

#[test]
fn a_permission_prompt_offers_only_its_one_time_options() {
    let d = parsed(CLAUDE_PERMISSION);
    assert_eq!(d.prompt, Prompt::Permission);
    assert_eq!(
        d.question,
        "Bash command Push acme-branch to origin git push origin acme-branch Do you want to proceed?"
    );
    let kinds: Vec<ChoiceKind> = d.choices.iter().map(|c| c.kind).collect();
    assert_eq!(
        kinds,
        [
            ChoiceKind::Pick,
            ChoiceKind::Lasting,
            ChoiceKind::Lasting,
            ChoiceKind::Pick
        ]
    );
    assert_eq!(d.offered(), ["Yes", "No"]);
    // Never chosen, by number or by name.
    for answer in [
        "2",
        "3",
        "2: and push",
        "Yes, and don’t ask again for: git push *",
        "yes, and don't ask again",
        "1: and switch to auto mode",
    ] {
        let plan = d.plan(answer).map_err(|e| e.to_string());
        assert!(
            plan.as_ref()
                .is_err_and(|e| e.contains("lasting permission") || e.contains("names none")),
            "{answer}: {plan:?}"
        );
    }
    assert_eq!(d.plan("yes").ok(), Some(Plan::Select { n: 1, then: None }));
    assert_eq!(d.plan("4").ok(), Some(Plan::Select { n: 4, then: None }));
    // Codex's "don't ask again" is lasting too.
    let codex = parsed(CODEX);
    assert_eq!(codex.prompt, Prompt::Permission);
    assert_eq!(
        codex.offered(),
        [
            "Yes, proceed (y)",
            "No, and tell Codex what to do differently (esc)"
        ]
    );
}

/// A fake `rex` whose agent reports `status` and whose screen is `screen`.
fn rex_showing(dir: &std::path::Path, status: &str, screen: &str) -> RexCli {
    let path = dir.join("screen.txt");
    std::fs::write(&path, screen).unwrap_or_else(|e| unreachable!("{e}"));
    crate::test_rex::script(
        dir,
        &format!(
            "  'block call'*program_status) echo '{status}'; exit 0 ;;\n  capture*) cat '{}'; exit 0 ;;",
            path.display()
        ),
    )
}

const ASKING: &str =
    r#"{"records":[{"state":"blocked","kind":"question","msg":"answer: Which colour?"}]}"#;

fn captures(dir: &std::path::Path) -> usize {
    crate::test_rex::calls(dir)
        .lines()
        .filter(|l| l.starts_with("capture "))
        .count()
}

#[test]
fn a_failed_announcement_is_retried_until_the_sous_chef_takes_it() {
    let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
    let (home, meta) = house(tmp.path(), "claude");
    let rex = rex_showing(tmp.path(), ASKING, CLAUDE);
    let told = std::cell::RefCell::new(Vec::new());
    let down = |_: &TaskMeta, q: &Question, _: &str| -> Result<bool> {
        told.borrow_mut().push(("down", q.n));
        bail!("the sous-chef's tab did not answer")
    };
    let up = |_: &TaskMeta, q: &Question, line: &str| -> Result<bool> {
        assert!(
            line.contains("Which colour should the acme widget use?"),
            "{line}"
        );
        told.borrow_mut().push(("up", q.n));
        Ok(true)
    };
    let look = |announce: &Announce<'_>| {
        let now = home.load(&meta.id).unwrap_or_else(|e| unreachable!("{e}"));
        follow_in(&home, &rex, &now, Some(Prompt::Question), announce)
    };
    assert!(look(&down).is_err(), "the failure is reported");
    let filed = Filed::of(&home.load(&meta.id).unwrap_or_else(|e| unreachable!("{e}")));
    assert_eq!(filed.map(|f| (f.q, f.announced)), Some((1, false)));
    // The next look tells it again, without reading the screen again.
    assert!(look(&up).is_ok());
    let filed = Filed::of(&home.load(&meta.id).unwrap_or_else(|e| unreachable!("{e}")));
    assert_eq!(filed.map(|f| f.announced), Some(true));
    // Told: later looks say nothing more, and nothing is filed twice.
    assert!(look(&up).is_ok());
    assert_eq!(*told.borrow(), [("down", 1), ("up", 1)]);
    assert_eq!(captures(tmp.path()), 1);
    assert_eq!(kitchn_core::questions(&home, &meta.id).len(), 1);
}

#[test]
fn a_sous_chef_that_is_off_leaves_the_question_to_tell_again() {
    let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
    let (home, meta) = house(tmp.path(), "claude");
    let rex = rex_showing(tmp.path(), ASKING, CLAUDE);
    let off = |_: &TaskMeta, _: &Question, _: &str| -> Result<bool> { Ok(false) };
    assert!(follow_in(&home, &rex, &meta, Some(Prompt::Question), &off).is_ok());
    let filed = Filed::of(&home.load(&meta.id).unwrap_or_else(|e| unreachable!("{e}")));
    assert_eq!(filed.map(|f| f.announced), Some(false));
}

#[test]
fn the_watcher_reads_a_dialogs_screen_once() {
    let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
    let (home, meta) = house(tmp.path(), "claude");
    let rex = rex_showing(tmp.path(), ASKING, CLAUDE);
    let ok = |_: &TaskMeta, _: &Question, _: &str| -> Result<bool> { Ok(true) };
    for _ in 0..3 {
        let now = home.load(&meta.id).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(follow_in(&home, &rex, &now, Some(Prompt::Question), &ok).is_ok());
    }
    assert_eq!(captures(tmp.path()), 1);
    assert_eq!(kitchn_core::questions(&home, &meta.id).len(), 1);
    // A permission prompt is filed as one, whatever its options say.
    let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
    let (home, meta) = house(tmp.path(), "claude");
    let rex = rex_showing(tmp.path(), ASKING, CLAUDE);
    assert!(follow_in(&home, &rex, &meta, Some(Prompt::Permission), &ok).is_ok());
    let filed = Filed::of(&home.load(&meta.id).unwrap_or_else(|e| unreachable!("{e}")));
    assert_eq!(filed.map(|f| f.prompt), Some(Prompt::Permission));
}

/// A fake `rex` whose pane shows Claude's question with `text` typed in its
/// free field; each Enter after the first `eats` closes the dialog.
fn field(dir: &std::path::Path, text: &str, eats: u32) -> RexCli {
    let d = dir.display();
    let typed = CLAUDE.replace("4. Type something else", &format!("4. {text}"));
    for (name, screen) in [("screen", CLAUDE), ("typed", &typed), ("gone", "$ ")] {
        std::fs::write(dir.join(name), screen).unwrap_or_else(|e| unreachable!("{e}"));
    }
    crate::test_rex::script(
        dir,
        &format!(
            "  capture*) cat '{d}/screen'; exit 0 ;;\n  'send -s'*' 4') exit 0 ;;\n  'send -s'*) cp '{d}/typed' '{d}/screen'; echo {eats} > '{d}/eats'; exit 0 ;;\n  *' enter') n=$(cat '{d}/eats'); if [ \"$n\" -gt 0 ]; then echo $((n - 1)) > '{d}/eats'; else cp '{d}/gone' '{d}/screen'; fi; exit 0 ;;"
        ),
    )
}

fn enters(dir: &std::path::Path) -> usize {
    crate::test_rex::calls(dir).matches(" enter").count()
}

#[test]
fn free_text_in_a_dialog_gets_enter_again_until_it_is_taken() {
    let block = BlockId::new("block:1").unwrap_or_else(|e| unreachable!("{e}"));
    let asked = parsed(CLAUDE);
    let plan = Plan::Write {
        n: 4,
        text: "teal please".into(),
    };
    assert_eq!(
        parsed(&CLAUDE.replace("4. Type something else", "4. teal please")).question,
        asked.question
    );
    for (eats, pressed) in [(0, 1), (1, 2)] {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let rex = field(tmp.path(), "teal please", eats);
        let order = deliver(&rex, Agent::Claude, &block, &plan, &asked);
        assert_eq!(order.ok(), Some(None));
        assert_eq!(enters(tmp.path()), pressed);
    }
    // Never taken: an error, not a delivery.
    let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
    let rex = field(tmp.path(), "teal please", ENTERS);
    let Err(e) = deliver(&rex, Agent::Claude, &block, &plan, &asked) else {
        unreachable!("text left in the dialog is not delivered");
    };
    assert_eq!(
        e.downcast_ref::<NotSent>(),
        Some(&NotSent::Held { enters: ENTERS }),
        "{e:#}"
    );
    assert_eq!(enters(tmp.path()), usize::try_from(ENTERS).unwrap_or(0));
}

#[test]
fn another_dialog_with_the_same_question_gets_no_enter() {
    let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
    let d = tmp.path().display();
    let next = CLAUDE.replace("1. red", "1. teal please");
    for (name, screen) in [("screen", CLAUDE), ("next", next.as_str())] {
        std::fs::write(tmp.path().join(name), screen).unwrap_or_else(|e| unreachable!("{e}"));
    }
    let rex = crate::test_rex::script(
        tmp.path(),
        &format!(
            "  capture*) cat '{d}/screen'; exit 0 ;;\n  *' enter') cp '{d}/next' '{d}/screen'; exit 0 ;;\n  send*) exit 0 ;;"
        ),
    );
    let block = BlockId::new("block:1").unwrap_or_else(|e| unreachable!("{e}"));
    let plan = Plan::Write {
        n: 4,
        text: "teal please".into(),
    };
    let order = deliver(&rex, Agent::Claude, &block, &plan, &parsed(CLAUDE));
    assert_eq!(order.ok(), Some(None));
    assert_eq!(enters(tmp.path()), 1, "its options changed: another dialog");
}
