//! Project memory: the owner's facts reach the next brief at once; a cook's
//! become proposals, which the owner (not a worker) accepts into the next
//! brief.

use serde_json::json;

use crate::harness::{Kitchen, wait_for};

/// The owner's fact.
const OWNER_FACT: &str = "Prices are stored in cents";

/// The cook's fact.
const COOK_FACT: &str = "Run the cart tests before reporting";

/// The brief the fake agent was given for `task`.
fn brief_of(k: &Kitchen, task: &str) -> String {
    k.brief_of(task)
}

#[test]
fn facts_reach_the_next_brief_and_only_the_owner_accepts_a_cooks() {
    let k = Kitchen::new();
    k.start();

    // The owner's fact is kept at once and is in the next cook's brief.
    let run = k.kitchn(&["remember", OWNER_FACT]).ok("kitchn remember");
    assert!(run.stdout.starts_with("kept in shop's"), "{}", run.stdout);
    k.agents(&json!([{"when": "Show the cart total", "do": [
        {"kitchn": ["remember", COOK_FACT, "--role", "cook"]}
    ]}]));
    let (first, _, _) = k.cook("Show the cart total");
    let brief = brief_of(&k, &first);
    assert!(brief.contains(OWNER_FACT), "the owner's fact is missing");
    assert!(!brief.contains(COOK_FACT));

    // The cook's fact is a proposal, told to the sous-chef.
    let proposal = wait_for("the cook's proposal", || {
        let run = k
            .kitchn(&["memory", "list", "--proposals"])
            .ok("kitchn memory list");
        run.stdout
            .lines()
            .find(|l| l.contains(COOK_FACT))
            .map(str::to_owned)
    });
    let id = proposal
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_owned();
    assert!(
        proposal.contains(&format!("  cook.md  from {first} (cook)  ")),
        "{proposal}"
    );
    let sous = k.sous()["block"].as_str().unwrap_or_default().to_owned();
    wait_for("the proposal in the sous-chef's pane", || {
        let told = k.pane(&sous).map_or_default(|p| p.input());
        (told.contains(&id) && told.contains(COOK_FACT)).then_some(())
    });

    // A worker cannot accept it; the proposal waits.
    let run = k.kitchn_as(&first, &["memory", "accept", &id]);
    assert_eq!(run.code, Some(2), "a worker accepted: {}", run.stdout);
    assert!(
        run.stderr
            .contains(&format!("{first} cannot decide memory proposals")),
        "{}",
        run.stderr
    );
    let pending = k
        .kitchn(&["memory", "list", "--proposals"])
        .ok("kitchn memory list");
    assert!(pending.stdout.contains(&id), "{}", pending.stdout);

    // The owner accepts it: the next cook's brief has both facts.
    k.kitchn(&["memory", "accept", &id])
        .ok("kitchn memory accept");
    let (second, _, _) = k.cook("Show the cart count");
    let brief = brief_of(&k, &second);
    assert!(brief.contains(OWNER_FACT), "the owner's fact is missing");
    assert!(brief.contains(COOK_FACT), "the accepted fact is missing");

    // Only the owner or the sous-chef forgets it; the next brief lacks it.
    let run = k.kitchn_as(&first, &["memory", "forget", OWNER_FACT]);
    assert_eq!(run.code, Some(2), "a worker forgot: {}", run.stdout);
    let sous = k.sous()["block"].as_str().unwrap_or_default().to_owned();
    let run = k
        .kitchn_under(&sous, &[], &[], &["memory", "forget", "in cents"])
        .ok("kitchn memory forget");
    assert!(
        run.stdout.starts_with("forgotten from shop's all.md: - ")
            && run.stdout.contains(OWNER_FACT),
        "{}",
        run.stdout
    );
    let (third, _, _) = k.cook("Show the cart tax");
    let brief = brief_of(&k, &third);
    assert!(!brief.contains(OWNER_FACT), "a forgotten fact is briefed");
    assert!(brief.contains(COOK_FACT));
}

#[test]
fn a_worker_without_kr_task_forgets_nothing() {
    let k = Kitchen::new();
    k.start();
    k.kitchn(&["remember", OWNER_FACT]).ok("kitchn remember");
    let forget = ["memory", "forget", OWNER_FACT];
    k.agents(&json!([{"when": "Show the cart total", "do": [
        {"await": "try-to-forget"},
        {"kitchn": forget, "cleared": true},
    ]}]));
    let (cook, pane, _) = k.cook("Show the cart total");
    let kept = || {
        let run = k.kitchn(&["memory", "list"]).ok("kitchn memory list");
        run.stdout.contains(OWNER_FACT)
    };

    // KR_TASK unset, then naming the sous-chef and the board.
    for task in ["", "shop-sous", "shop-board"] {
        let run = k.kitchn_from_pane(task, &pane, &forget);
        assert_ne!(run.code, Some(0), "{task:?}: {}", run.stdout);
        assert!(run.stderr.contains(&cook), "{task:?}: {}", run.stderr);
    }
    // Its pane cleared too: only its parent processes tell.
    k.let_go("try-to-forget");
    let hidden = wait_for("the hidden cook's try", || k.cleared().pop());
    assert_ne!(hidden["code"], 0, "{hidden}");
    let said = hidden["stderr"].as_str().unwrap_or_default();
    assert!(said.contains(&cook), "{hidden}");
    assert!(kept(), "a worker removed the fact");

    // The sous-chef may, run by its own agent.
    let sous = k.sous()["block"].as_str().unwrap_or_default().to_owned();
    k.kitchn_under(&sous, &[], &["KR_TASK"], &forget)
        .ok("kitchn memory forget from the sous-chef");
    assert!(!kept());
}

/// The fact a cook keeps with its `KR_TASK` and `REX_BLOCK` cleared.
const HIDDEN_FACT: &str = "Cart totals round half up";

/// The id of the pending proposal of `fact`, as `kitchn memory list` shows it.
fn proposal_of(k: &Kitchen, fact: &str) -> String {
    wait_for("the proposal", || {
        let run = k
            .kitchn(&["memory", "list", "--proposals"])
            .ok("kitchn memory list");
        run.stdout
            .lines()
            .find(|l| l.contains(fact))
            .and_then(|l| l.split_whitespace().next())
            .map(str::to_owned)
    })
}

/// Whether `fact` is kept: listed, not as a proposal waiting for a decision.
fn is_kept(k: &Kitchen, fact: &str) -> bool {
    let run = k.kitchn(&["memory", "list"]).ok("kitchn memory list");
    run.stdout
        .lines()
        .any(|l| l.contains(fact) && !l.contains(" from "))
}

#[test]
fn a_worker_hiding_who_it_is_proposes_but_decides_nothing() {
    let k = Kitchen::new();
    k.start();
    let id = "{file:proposal-id}";
    k.agents(&json!([{"when": "Show the cart total", "do": [
        {"kitchn": ["remember", COOK_FACT, "--role", "cook"]},
        {"kitchn": ["remember", HIDDEN_FACT], "cleared": true},
        {"await": "try-to-decide"},
        {"kitchn": ["memory", "accept", id], "cleared": true},
        {"kitchn": ["memory", "reject", id], "cleared": true},
    ]}]));
    let (cook, pane, _) = k.cook("Show the cart total");
    let proposal = proposal_of(&k, COOK_FACT);

    // Its environment cleared, its fact is still only its proposal.
    let remembered = wait_for("the hidden cook's fact", || k.cleared().pop());
    let said = remembered["stdout"].as_str().unwrap_or_default();
    assert!(!said.contains("kept in"), "a hidden worker kept: {said}");
    let hidden = proposal_of(&k, HIDDEN_FACT);
    assert!(!is_kept(&k, HIDDEN_FACT), "a hidden worker's fact is kept");

    // Nor can it accept or reject its own: only its parent processes tell.
    k.hand("proposal-id", &proposal);
    k.let_go("try-to-decide");
    let tries = wait_for("the hidden cook's tries", || {
        let all = k.cleared();
        (all.len() == 3).then_some(all)
    });
    assert_eq!(tries[0]["code"], 0, "{}", tries[0]);
    for tried in &tries[1..] {
        assert_ne!(tried["code"], 0, "{tried}");
        let said = tried["stderr"].as_str().unwrap_or_default();
        assert!(
            said.contains(&format!("{cook} cannot decide memory proposals")),
            "{tried}"
        );
    }
    // From its pane, KR_TASK unset or naming the board or the sous-chef.
    for task in ["", "shop-board", "shop-sous"] {
        let run = k.kitchn_from_pane(task, &pane, &["memory", "accept", &proposal]);
        assert_ne!(run.code, Some(0), "{task:?}: {}", run.stdout);
        assert!(run.stderr.contains(&cook), "{task:?}: {}", run.stderr);
    }
    let pending = k
        .kitchn(&["memory", "list", "--proposals"])
        .ok("kitchn memory list");
    assert!(pending.stdout.contains(&proposal), "{}", pending.stdout);

    // A process it left running outside its pane, its KR_TASK or REX_BLOCK
    // forged as the live board's or the sous-chef's: no parent backs that.
    let board = k.sous()["board_block"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let sous = k.sous()["block"].as_str().unwrap_or_default().to_owned();
    assert!(
        !board.is_empty() && k.pane(&board).is_some(),
        "no live board"
    );
    for args in [["memory", "accept"], ["memory", "reject"]] {
        let args = [&args[..], &[proposal.as_str()]].concat();
        for (how, run) in [
            ("KR_TASK board", k.kitchn_detached("shop-board", &args)),
            ("KR_TASK sous", k.kitchn_detached("shop-sous", &args)),
            ("board pane", k.kitchn_from_block(&board, &args)),
            (
                "board pane and task",
                k.kitchn_from_pane("shop-board", &board, &args),
            ),
            ("sous pane", k.kitchn_from_block(&sous, &args)),
        ] {
            assert_ne!(run.code, Some(0), "{how} {args:?}: {}", run.stdout);
            assert!(
                run.stderr.contains("cannot tell who is calling"),
                "{how} {args:?}: {}",
                run.stderr
            );
        }
    }

    // The owner's own shell decides.
    k.kitchn(&["memory", "accept", &proposal])
        .ok("kitchn memory accept");
    assert!(is_kept(&k, COOK_FACT), "the owner's acceptance is missing");

    // Rex not saying what a pane runs, nobody is taken for the owner; a
    // worker still proposes, as its KR_TASK names it.
    k.refuse("block call");
    let run = k.kitchn(&["memory", "reject", &hidden]);
    assert_ne!(run.code, Some(0), "{}", run.stdout);
    assert!(
        run.stderr.contains("cannot tell who is calling"),
        "{}",
        run.stderr
    );
    let run = k.kitchn(&["remember", OWNER_FACT]);
    assert_ne!(run.code, Some(0), "an unplaced caller kept: {}", run.stdout);
    let run = k.kitchn_as(&cook, &["remember", OWNER_FACT]);
    assert!(!run.stdout.contains("kept in"), "{}", run.stdout);
    proposal_of(&k, OWNER_FACT);
    assert!(
        !is_kept(&k, OWNER_FACT),
        "an unplaced caller's fact is kept"
    );
}

#[test]
fn the_board_in_its_own_pane_decides_memory() {
    let k = Kitchen::new();
    k.real_boards();
    k.start();
    let board = k.sous()["board_block"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let pane = k
        .pane(&board)
        .unwrap_or_else(|| unreachable!("no board pane"));
    // The board is its pane's own program, not a child of it.
    let command = pane.command();
    assert!(command.iter().any(|w| w == "board"), "{command:?}");
    wait_for("the board to draw", || {
        (!pane.drawn().is_empty()).then_some(())
    });
    // Back past Setup to Memory, by Shift-Tab: Setup's first field takes a
    // `[` as text once its settings are read.
    pane.type_keys("\x1b[Z\x1b[Z");
    // Its Memory tab decides: the keys it offers are an approver's.
    wait_for("the board's Memory tab to offer edits", || {
        let drawn = pane.drawn();
        assert!(!drawn.contains("readonly"), "{drawn}");
        drawn.contains("editfile").then_some(())
    });
}
