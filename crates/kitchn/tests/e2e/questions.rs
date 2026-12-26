//! A cook's question reaches the sous-chef, shows on the status, and the
//! answer is typed into the cook's pane and recorded, never taken as the
//! owner's from a process only its `KR_TASK` or `REX_BLOCK` names; the keeps-closing
//! notice is the owner's alone to answer; an answer is delivered once, to
//! the question it names, and one with nothing open is refused, as is one
//! without a number while several are open; an answer
//! the owner gives in the sous-chef's tab leaves the board, as does a
//! permission prompt answered in the cook's own tab.

use serde_json::json;

use crate::harness::{Kitchen, wait_for};

/// What the cook asks.
const QUESTION: &str = "Show prices with or without tax?";

#[test]
fn a_cooks_question_is_answered_into_its_pane() {
    let k = Kitchen::new();
    k.start();
    k.agents(&json!([{"when": "Show the shop's prices", "do": [
        {"kitchn": ["ask", QUESTION, "--option", "with tax", "--option", "without",
                    "--recommend", "1", "--action", "decision"]},
        {"status": "idle"}
    ]}]));
    let (id, block, _) = k.cook("Show the shop's prices on the page");

    // The question reaches the sous-chef's pane and the status.
    let sous_block = k.sous()["block"].as_str().unwrap_or_default().to_owned();
    let sous = k
        .pane(&sous_block)
        .unwrap_or_else(|| unreachable!("no sous-chef pane"));
    wait_for("the question in the sous-chef's pane", || {
        sous.input().contains(QUESTION).then_some(())
    });
    let asked = k.questions(&id);
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert_eq!(asked[0]["text"], QUESTION);
    assert_eq!(asked[0]["options"], json!(["with tax", "without"]));
    assert!(asked[0]["answered_at"].is_null());
    let status = wait_for("status to show the question", || {
        let run = k.kitchn(&["status"]).ok("kitchn status");
        run.stdout
            .lines()
            .find(|l| l.trim_start().starts_with(&id) && l.contains("blocked:question"))
            .map(str::to_owned)
    });
    // With its agent and state.
    assert!(status.contains("  claude  blocked:question"), "{status}");

    // A process outside every pane whose KR_TASK or REX_BLOCK names the
    // live board or the sous-chef does not answer as the owner.
    let board = k.sous()["board_block"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    assert!(
        !board.is_empty() && k.pane(&board).is_some(),
        "no live board"
    );
    let as_owner = ["answer", "--by", "owner", &id, "without"];
    for (how, run) in [
        ("KR_TASK board", k.kitchn_detached("shop-board", &as_owner)),
        ("KR_TASK sous", k.kitchn_detached("shop-sous", &as_owner)),
        ("board pane", k.kitchn_from_block(&board, &as_owner)),
        (
            "board pane and task",
            k.kitchn_from_pane("shop-board", &board, &as_owner),
        ),
    ] {
        assert_ne!(run.code, Some(0), "{how}: {}", run.stdout);
        assert!(
            run.stderr.contains("cannot tell who is calling"),
            "{how}: {}",
            run.stderr
        );
    }
    assert!(k.questions(&id)[0]["answered_at"].is_null());

    // The sous-chef answers: typed into the cook's pane, and recorded.
    k.kitchn_as("shop-sous", &["answer", &id, "with tax"])
        .ok("kitchn answer");
    let cook = k
        .pane(&block)
        .unwrap_or_else(|| unreachable!("no cook pane"));
    assert!(
        cook.input().contains("with tax\n"),
        "not typed into the cook's pane: {:?}",
        cook.input()
    );
    let answered = k.questions(&id);
    assert_eq!(answered[0]["answer"], "with tax");
    assert!(answered[0]["answered_at"].is_string());
    let status = k.kitchn(&["status"]).ok("kitchn status");
    assert!(
        !status.stdout.contains("blocked:question"),
        "{}",
        status.stdout
    );
}

#[test]
fn only_the_owner_answers_the_keeps_closing_notice() {
    let k = Kitchen::new();
    k.start();
    let (cook, _, _) = k.cook("Tidy the shop's footer");
    // The sous-chef keeps closing: keep-alive reopens it until the cap,
    // then asks the owner instead.
    for _ in 0..3 {
        let block = k.sous()["block"].as_str().unwrap_or_default().to_owned();
        k.close_pane(&block);
        k.kitchn(&["souschef", "ensure", "--all"])
            .ok("kitchn souschef ensure --all");
    }
    let notice = wait_for("the keeps-closing notice", || {
        k.questions("shop-sous")
            .into_iter()
            .find(|q| q["answered_at"].is_null())
    });
    let n = notice["n"].to_string();

    // A worker cannot answer it, nor can the sous-chef as itself.
    for who in [cook.as_str(), "shop-sous"] {
        let run = k.kitchn_as(who, &["answer", "--q", &n, "shop-sous", "reopen it"]);
        assert_eq!(run.code, Some(2), "{who} answered: {}", run.stdout);
        assert!(
            run.stderr.contains(&format!("only the owner answers Q{n}")),
            "{who}: {}",
            run.stderr
        );
    }
    assert!(
        k.questions("shop-sous")
            .iter()
            .any(|q| q["n"] == notice["n"] && q["answered_at"].is_null())
    );

    // The owner can.
    k.kitchn(&[
        "answer",
        "--by",
        "owner",
        "--q",
        &n,
        "shop-sous",
        "reopen it",
    ])
    .ok("the owner's answer");
    assert!(
        k.questions("shop-sous")
            .iter()
            .any(|q| q["n"] == notice["n"] && q["answered_at"].is_string())
    );
}

#[test]
fn an_answer_is_delivered_once_and_only_to_the_question_it_names() {
    let k = Kitchen::new();
    k.start();
    k.agents(&json!([{"when": "List the shop's opening hours", "do": [
        {"kitchn": ["ask", "Weekdays only?"]},
        {"kitchn": ["ask", "Show holidays?"]},
        {"status": "idle"}
    ]}]));
    let (id, block, _) = k.cook("List the shop's opening hours on the page");
    let asked = wait_for("both questions", || {
        let qs = k.questions(&id);
        (qs.len() == 2).then_some(qs)
    });
    let second = asked[1]["n"].to_string();
    let cook = k
        .pane(&block)
        .unwrap_or_else(|| unreachable!("no cook pane"));
    let sous_block = k.sous()["block"].as_str().unwrap_or_default().to_owned();
    let sous = k
        .pane(&sous_block)
        .unwrap_or_else(|| unreachable!("no sous-chef pane"));
    // Both questions typed into the sous-chef's pane, each with its Enter,
    // before anything is compared.
    wait_for("both questions in the sous-chef's pane", || {
        let shown = sous.input();
        (shown
            .lines()
            .filter(|l| l.contains("kitchn question from"))
            .count()
            == 2
            && shown.ends_with('\n'))
        .then_some(())
    });

    // A numbered answer answers that question alone.
    k.kitchn_as("shop-sous", &["answer", "--q", &second, &id, "no holidays"])
        .ok("the numbered answer");
    let after = k.questions(&id);
    assert!(after[0]["answered_at"].is_null(), "{after:?}");
    assert_eq!(after[1]["answer"], "no holidays");
    let typed = format!("(Q{second}): no holidays\n");
    assert_eq!(
        cook.input().matches(&typed).count(),
        1,
        "{:?}",
        cook.input()
    );

    // Answering it again is refused with its answer, and nothing is typed
    // into either pane.
    let typed = || (cook.input(), sous.input());
    let before = typed();
    let again = k.kitchn_as(
        "shop-sous",
        &["answer", "--q", &second, &id, "holidays too"],
    );
    assert_eq!(again.code, Some(2), "answered twice: {}", again.stdout);
    assert!(
        again
            .stderr
            .contains(&format!("Q{second} is already answered: no holidays")),
        "{}",
        again.stderr
    );
    assert_eq!(typed(), before, "a refused answer was typed");
    assert_eq!(k.questions(&id)[1]["answer"], "no holidays");

    // An unnumbered answer takes the one still open; then none is left.
    k.kitchn_as("shop-sous", &["answer", &id, "weekdays only"])
        .ok("the open question's answer");
    assert_eq!(k.questions(&id)[0]["answer"], "weekdays only");
    let before = typed();
    let none = k.kitchn_as("shop-sous", &["answer", &id, "and Sundays"]);
    assert_eq!(none.code, Some(2), "answered nothing: {}", none.stdout);
    assert!(
        none.stderr.contains(&format!("{id} has no open question")),
        "{}",
        none.stderr
    );
    assert_eq!(typed(), before, "an answer to nothing was typed");
}

/// The second gift-card question as kitchn lists it: its first line, cut
/// to 80 characters.
const AMOUNTS: &str =
    "Which amounts? The shop sells 20 and 50 today, and the card printer takes any a…";

#[test]
fn an_unnumbered_answer_is_refused_while_several_questions_are_open() {
    let k = Kitchen::new();
    k.start();
    k.agents(&json!([{"when": "Price the shop's gift cards", "do": [
        {"kitchn": ["ask", "Sell gift cards online?"]},
        {"kitchn": ["ask", "Which amounts? The shop sells 20 and 50 today, and the card \
                    printer takes any amount from 5 to 500 in steps of 5."]},
        {"status": "idle"}
    ]}]));
    let (id, block, _) = k.cook("Price the shop's gift cards on the page");
    wait_for("both questions", || {
        (k.questions(&id).len() == 2).then_some(())
    });
    let cook = k
        .pane(&block)
        .unwrap_or_else(|| unreachable!("no cook pane"));
    let typed_before = cook.input();

    // Neither the sous-chef nor the owner settles both with one answer:
    // kitchn lists them, records nothing and types nothing.
    let listed = format!(
        "{id} has 2 open questions; pass --q <n> to answer one: \
         Q1 Sell gift cards online? · Q2 {AMOUNTS}"
    );
    for refused in [
        k.kitchn_as("shop-sous", &["answer", &id, "yes"]),
        k.kitchn(&["answer", "--by", "owner", &id, "yes"]),
    ] {
        assert_eq!(refused.code, Some(2), "answered: {}", refused.stdout);
        assert!(refused.stderr.contains(&listed), "{}", refused.stderr);
    }
    assert!(
        k.questions(&id).iter().all(|q| q["answered_at"].is_null()),
        "a refused answer was recorded"
    );
    assert_eq!(cook.input(), typed_before, "a refused answer was typed");

    // Named, it settles that one and says so before typing it.
    let named = k
        .kitchn(&["answer", "--by", "owner", "--q", "1", &id, "online too"])
        .ok("the numbered answer");
    assert!(
        named.stdout.starts_with(&format!(
            "recorded as Q1 of {id}: Sell gift cards online?\n"
        )),
        "{}",
        named.stdout
    );
    // Then the one left takes an unnumbered answer, named by its first line.
    let sole = k
        .kitchn_as("shop-sous", &["answer", &id, "20 and 50"])
        .ok("the one open question's answer");
    assert!(
        sole.stdout
            .starts_with(&format!("recorded as Q2 of {id}: {AMOUNTS}\n")),
        "{}",
        sole.stdout
    );
    let answers: Vec<String> = k
        .questions(&id)
        .iter()
        .map(|q| q["answer"].as_str().unwrap_or_default().to_owned())
        .collect();
    assert_eq!(answers, ["online too", "20 and 50"]);
    assert_eq!(cook.input().matches("(Q1): online too\n").count(), 1);
    assert_eq!(cook.input().matches("(Q2): 20 and 50\n").count(), 1);
}

#[test]
fn an_answer_relayed_from_the_sous_chefs_tab_leaves_the_board() {
    let k = Kitchen::new();
    k.start();
    let sous_block = k.sous()["block"].as_str().unwrap_or_default().to_owned();
    let sous = k
        .pane(&sous_block)
        .unwrap_or_else(|| unreachable!("no sous-chef pane"));
    for text in ["Ship the footer today?", "Rename the shop?"] {
        k.kitchn_as(
            "shop-sous",
            &["ask", text, "--option", "yes", "--option", "no"],
        )
        .ok("the sous-chef's question");
    }
    let open = || -> Vec<u32> {
        k.questions("shop-sous")
            .iter()
            .filter(|q| q["answered_at"].is_null())
            .filter_map(|q| q["n"].as_u64())
            .filter_map(|n| u32::try_from(n).ok())
            .collect()
    };
    let asked = open();
    let [first, second] = asked.as_slice() else {
        unreachable!("two open questions: {asked:?}")
    };
    let board = || k.kitchn(&["status"]).ok("kitchn status").stdout;
    assert!(board().contains("2 questions need you"), "{}", board());

    // With two open, an unnumbered relay names neither: refused, listing
    // both, recording and typing nothing.
    let before = sous.input();
    let relay = |args: &[&str]| k.kitchn_under(&sous_block, &[], &[], args);
    let refused = relay(&["answer", "--relayed", "shop-sous", "yes"]);
    assert_eq!(refused.code, Some(2), "relayed: {}", refused.stdout);
    for want in [
        "shop-sous has 2 open questions".to_owned(),
        format!("Q{first} Ship the footer today?"),
        format!("Q{second} Rename the shop?"),
    ] {
        assert!(refused.stderr.contains(&want), "{want}: {}", refused.stderr);
    }
    assert_eq!(open(), asked, "a refused relay recorded something");
    assert_eq!(
        sous.input(),
        before,
        "a refused relay typed into the sous pane"
    );

    // Numbered, then the one left without a number: both leave the board,
    // and nothing at all is typed into the sous-chef's pane by either.
    let n = first.to_string();
    let before = sous.input();
    relay(&["answer", "--relayed", "--q", &n, "shop-sous", "yes"]).ok("the numbered relay");
    assert_eq!(
        sous.input(),
        before,
        "the numbered relay typed into the sous pane"
    );
    assert_eq!(open(), [*second]);
    assert!(board().contains("1 question needs you"), "{}", board());
    let before = sous.input();
    relay(&["answer", "--relayed", "shop-sous", "keep the name"]).ok("the unnumbered relay");
    assert_eq!(
        sous.input(),
        before,
        "the unnumbered relay typed into the sous pane"
    );
    assert_eq!(open(), [] as [u32; 0]);
    let answered = k.questions("shop-sous");
    let by: Vec<(&str, &str)> = answered
        .iter()
        .map(|q| {
            (
                q["answer"].as_str().unwrap_or_default(),
                q["answered_by"].as_str().unwrap_or_default(),
            )
        })
        .collect();
    assert_eq!(by, [("yes", "owner"), ("keep the name", "owner")]);
    assert!(!board().contains("need"), "{}", board());
}

#[test]
fn a_relay_comes_only_from_the_projects_sous_chef() {
    let k = Kitchen::new();
    k.start();
    k.kitchn_as("shop-sous", &["ask", "Ship the footer today?"])
        .ok("the sous-chef's question");
    // --by sous-chef with --relayed is refused before anything is read.
    let as_sous = k.kitchn_as(
        "shop-sous",
        &[
            "answer",
            "--by",
            "sous-chef",
            "--relayed",
            "shop-sous",
            "yes",
        ],
    );
    assert_eq!(
        as_sous.code,
        Some(2),
        "relayed as the sous-chef: {}",
        as_sous.stdout
    );
    assert!(
        as_sous
            .stderr
            .contains("--relayed records the owner's words"),
        "{}",
        as_sous.stderr
    );

    // A relay from the owner's terminal is refused: it is the sous-chef's.
    let from_owner = k.kitchn(&["answer", "--relayed", "shop-sous", "yes"]);
    assert_eq!(
        from_owner.code,
        Some(2),
        "relayed by the owner: {}",
        from_owner.stdout
    );
    assert!(
        from_owner
            .stderr
            .contains("only shop's sous-chef relays the owner's answer"),
        "{}",
        from_owner.stderr
    );
    assert!(
        k.questions("shop-sous")
            .iter()
            .all(|q| q["answered_at"].is_null()),
        "a refused relay recorded an answer"
    );
}

/// Claude's permission prompt, as its pane shows it.
const PROMPT: &str = include_str!("../fixtures/dialogs/claude-permission.txt");

/// From the board's first view to its Questions view.
const QUESTIONS_KEYS: &str = "]]";

#[test]
fn a_permission_prompt_that_is_gone_leaves_the_board() {
    let k = Kitchen::new();
    k.start();
    let asks = |then: &str| {
        json!([
            {"status": "blocked:kind=permission"},
            {"screen": PROMPT},
            {"await": then},
            {"status": "working"},
            {"await": "the-end"}
        ])
    };
    k.agents(&json!([
        {"when": "opening hours", "do": asks("answered-in-tab")},
        {"when": "holidays", "do": asks("the-end")}
    ]));
    let (worked, _, _) = k.cook("List the shop's opening hours on the page");
    let (released, _, _) = k.cook("List the shop's holidays on the page");
    let look = || {
        k.watcher_kitchn(None, &["status", "--json", "--record"])
            .ok("the watcher's look");
    };
    let open = |id: &str| {
        k.questions(id)
            .iter()
            .filter(|q| q["answered_at"].is_null())
            .count()
    };
    wait_for("both prompts filed", || {
        look();
        (open(&worked) == 1 && open(&released) == 1).then_some(())
    });
    let blocked = || -> Vec<bool> {
        let status = k.kitchn(&["status"]).ok("kitchn status").stdout;
        [&worked, &released]
            .iter()
            .map(|id| {
                status
                    .lines()
                    .any(|l| l.contains(id.as_str()) && l.contains("blocked:"))
            })
            .collect()
    };
    assert_eq!(blocked(), [true, true]);
    k.board_view_shows("shop", QUESTIONS_KEYS, "Do you want to proceed?");
    // One left open by a kitchn that released its task without a look.
    let record = k.kr_home().join("tasks").join(&released).join("meta.json");
    let mut task = k.task(&released);
    task["released_at"] = json!("2026-12-26T09:57:00Z");
    std::fs::write(&record, task.to_string()).unwrap_or_else(|e| unreachable!("{e}"));
    // The other answered in its own tab: the cook goes on.
    k.let_go("answered-in-tab");
    wait_for("both questions withdrawn", || {
        look();
        (open(&worked) == 0 && open(&released) == 0).then_some(())
    });
    for id in [&worked, &released] {
        let qs = k.questions(id);
        assert_eq!(qs.len(), 1, "{qs:?}");
        assert_eq!(qs[0]["answered_by"], "kitchn");
    }
    assert_eq!(
        k.questions(&released)[0]["answer"],
        format!("withdrawn: {released} was released; nothing was typed")
    );
    assert_eq!(
        k.questions(&worked)[0]["answer"],
        format!("withdrawn: its prompt is gone from {worked}'s screen; nothing was typed")
    );
    wait_for("status without either prompt", || {
        (blocked() == [false, false]).then_some(())
    });
    k.board_view_shows("shop", QUESTIONS_KEYS, "No open questions.");
    // The owner's answer from a board not redrawn yet.
    let late = k.kitchn(&["answer", "--by", "owner", "--q", "1", &worked, "yes"]);
    assert_eq!(late.code, Some(2), "{}", late.stdout);
    assert!(
        late.stderr.contains("Q1 was withdrawn: "),
        "{}",
        late.stderr
    );
    let calls = k.rex_calls();
    assert!(!calls.iter().any(|c| c.last().is_some_and(|w| w == "1")));
    k.let_go("the-end");
}
