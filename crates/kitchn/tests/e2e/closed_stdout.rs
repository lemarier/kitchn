//! `kitchn status --json | head -c1` in a kitchen with a cook: kitchn ends
//! quietly when its reader goes away, before or while it writes. An answer
//! is delivered whoever reads what `kitchn answer` prints, also when the
//! board that sent it quits; so is the work of the other commands that act
//! after they print.

use serde_json::json;

use crate::harness::{Kitchen, run_within, unread, wait_for};
use crate::trust::trusted;

#[test]
fn status_into_head_exits_quietly() {
    let k = Kitchen::new();
    k.start();
    k.cook("Show the shop's opening hours");
    let exe = env!("CARGO_BIN_EXE_kitchn");
    let err = k.root().join("status.err");
    // kitchn's own exit status, after the pipe: 0 when it wrote everything
    // before head left, 141 (SIGPIPE) when head left first.
    let script = format!(
        "'{exe}' status --json 2>'{}' | head -c1; echo \" ${{PIPESTATUS[0]}}\"",
        err.display()
    );
    for _ in 0..5 {
        let run = k.shell(&script).ok("the pipeline");
        let (head, code) = run.stdout.split_once(' ').unwrap_or_default();
        assert_eq!(head, "[");
        assert!(matches!(code.trim(), "0" | "141"), "kitchn exited {code}");
        assert_eq!(std::fs::read_to_string(&err).unwrap_or_default(), "");
    }
}

#[test]
fn status_into_a_pipe_already_closed_ends_with_sigpipe_and_no_message() {
    let k = Kitchen::new();
    k.start();
    k.cook("Show the shop's opening hours");
    // The reader is gone before kitchn writes: every run meets the broken
    // pipe, so this fails if kitchn stops handling it.
    let (reader, writer) = std::io::pipe().unwrap_or_else(|e| unreachable!("{e}"));
    drop(reader);
    let out = run_within(
        k.cmd().args(["status", "--json"]),
        Some(writer.into()),
        None,
    );
    assert_eq!(String::from_utf8_lossy(&out.stderr), "");
    assert_eq!(out.status.code(), Some(141));
}

/// A cook that asked whether to show tax: its id and its pane.
fn asking(k: &Kitchen) -> (String, String) {
    k.agents(&json!([{"when": "Show the shop's prices", "do": [
        {"kitchn": ["ask", "With tax?", "--option", "with tax", "--option", "without"]},
        {"status": "idle"}
    ]}]));
    let (id, block, _) = k.cook("Show the shop's prices on the page");
    wait_for("the cook's question", || {
        (k.questions(&id).len() == 1).then_some(())
    });
    k.settle();
    (id, block)
}

/// What was typed into `block`.
fn typed(k: &Kitchen, block: &str) -> String {
    k.pane(block).map(|p| p.input()).unwrap_or_default()
}

/// The sous-chef's pane.
fn sous(k: &Kitchen) -> String {
    k.sous()["block"].as_str().unwrap_or_default().to_owned()
}

/// Fails unless Q1 of `id` was answered "with tax", typed once into its
/// pane `block`, and the sous-chef told.
fn delivered(k: &Kitchen, id: &str, block: &str) {
    let q = k.questions(id).first().cloned().unwrap_or_default();
    assert_eq!(q["answer"], "with tax", "{q}");
    assert!(q["answered_at"].is_string(), "{q}");
    assert!(q["delivering"].is_null(), "{q}");
    let input = typed(k, block);
    assert_eq!(input.matches("(Q1): with tax\n").count(), 1, "{input}");
    let sous = sous(k);
    wait_for("the sous-chef told of the answer", || {
        typed(k, &sous).contains("Q1: with tax").then_some(())
    });
}

#[test]
fn an_answer_nobody_reads_is_delivered() {
    let k = Kitchen::new();
    k.start();
    k.sous_ready("shop");
    let (id, block) = asking(&k);

    // `kitchn answer` prints nothing before it claims the answer: a reader
    // gone from the start is one that went right after the claim.
    let answer = ["answer", "--by", "owner", "--q", "1", &id, "with tax"];
    assert_eq!(k.kitchn_unread(&answer), Some(0));
    delivered(&k, &id, &block);
}

#[test]
fn an_answer_refused_with_nobody_reading_still_fails_and_records_nothing() {
    let k = Kitchen::new();
    k.start();
    let (id, block) = asking(&k);
    let before = typed(&k, &block);

    let answer = ["answer", "--by", "owner", "--q", "7", &id, "with tax"];
    assert_eq!(k.kitchn_unread(&answer), Some(2));
    let q = k.questions(&id).first().cloned().unwrap_or_default();
    assert!(q["answered_at"].is_null(), "{q}");
    assert_eq!(typed(&k, &block), before);
}

#[test]
fn an_answer_sent_from_a_board_that_quits_is_delivered() {
    let k = Kitchen::new();
    k.real_boards();
    k.start();
    k.sous_ready("shop");
    let (id, block) = asking(&k);
    let board = k.sous()["board_block"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let pane = k
        .pane(&board)
        .unwrap_or_else(|| unreachable!("no board pane"));
    let shows = |what: &str| {
        wait_for(&format!("the board to draw {what:?}"), || {
            pane.drawn().contains(what).then_some(())
        });
    };
    shows("Withtax?");

    // The answer waits for the cook's lines, held here, so the board is gone
    // before it is claimed.
    let lines = k.kr_home().join("lines");
    std::fs::create_dir_all(&lines).unwrap_or_else(|e| unreachable!("{e}"));
    let held = std::fs::File::create(lines.join(format!("{id}.lock")))
        .unwrap_or_else(|e| unreachable!("{e}"));
    held.lock().unwrap_or_else(|e| unreachable!("{e}"));
    pane.type_keys("]]1\r");
    shows("AnswerQ1with:withtax");
    pane.type_keys("\r");
    wait_for("the board's answer", || {
        (!k.answers_given(&id).is_empty()).then_some(())
    });
    let pid = k.pane_pid(&board).to_string();
    pane.type_keys("q");
    wait_for("the board to quit", || {
        let ps = std::process::Command::new("ps")
            .args(["-o", "stat=", "-p", &pid])
            .output()
            .unwrap_or_else(|e| unreachable!("{e}"));
        let stat = String::from_utf8_lossy(&ps.stdout).trim().to_owned();
        (stat.is_empty() || stat.starts_with('Z')).then_some(())
    });
    assert!(k.questions(&id)[0]["answered_at"].is_null());

    held.unlock().unwrap_or_else(|e| unreachable!("{e}"));
    wait_for("the answer to be marked delivered", || {
        let q = k.questions(&id).first().cloned()?;
        (q["answered_at"].is_string() && q["delivering"].is_null()).then_some(())
    });
    delivered(&k, &id, &block);
}

/// `kitchn args` finishes with nobody reading, and says so by its status.
#[track_caller]
fn finishes(k: &Kitchen, args: &[&str]) {
    assert_eq!(k.kitchn_unread(args), Some(0), "kitchn {args:?}");
}

/// A cook marked done, its tab still open: its id and pane.
fn finished(k: &Kitchen, task: &str) -> (String, String) {
    let (id, block, _) = k.cook(task);
    k.kitchn(&["done", &id, "closing it"]).ok("kitchn done");
    (id, block)
}

#[test]
fn a_tab_opened_with_nobody_reading_gets_its_trust_prompt_answered() {
    let k = Kitchen::on_github();
    k.start();
    k.agents(&json!([{"when": "", "trust": true, "do": []}]));
    finishes(&k, &["issue", "draft", "Show the opening hours"]);
    assert_eq!(trusted(&k).len(), 1, "the drafter's");
    // Codex keeps its own list of trusted folders.
    finishes(&k, &["cook", "--agent", "codex", "Show the prices"]);
    assert_eq!(trusted(&k).len(), 2, "the cook's");
}

#[test]
fn a_tab_opened_again_with_nobody_reading_gets_its_conversation() {
    let k = Kitchen::new();
    k.start();
    let (id, mut block, _) = k.cook("Show the shop's opening hours");
    k.agents(&json!([
        {"when": "", "args": "--continue", "do": [{"resume_question": true}]}
    ]));
    for (n, command) in ["recover", "reopen"].into_iter().enumerate() {
        k.restore_as_shell(&block);
        finishes(&k, &[command, &id]);
        assert_eq!(k.resume_choices().len(), n + 1, "{command}: how to resume");
        block = k.task(&id)["block"].as_str().unwrap_or_default().to_owned();
    }
}

#[test]
fn every_task_named_or_found_is_acted_on_with_nobody_reading() {
    let k = Kitchen::new();
    k.start();
    let cooks = [
        finished(&k, "Show the shop's opening hours"),
        finished(&k, "Show the shop's prices"),
    ];
    let [(first, _), (second, _)] = &cooks;

    let protected = |id: &str| k.task(id)["protected_at"].is_string();
    finishes(&k, &["protect", first, second]);
    assert!(protected(first) && protected(second));
    finishes(&k, &["protect", "--off", first, second]);
    assert!(!protected(first) && !protected(second));
    // An unknown task still fails, after those before it.
    assert_eq!(k.kitchn_unread(&["protect", first, "no-such"]), Some(2));
    assert!(protected(first));
    k.kitchn(&["protect", "--off", first]).ok("protect --off");

    finishes(&k, &["tidy", "--confirm"]);
    for (id, block) in &cooks {
        assert!(k.pane(block).is_none(), "{id}'s tab is open");
    }

    let targets = [first, second].map(|id| {
        let wt = k.task(id)["worktree"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        std::path::Path::new(&wt).join("target")
    });
    for target in &targets {
        std::fs::create_dir_all(target).unwrap_or_else(|e| unreachable!("{e}"));
    }
    // Without --confirm it only prints, and stops with its reader.
    assert_eq!(k.kitchn_unread(&["clean"]), Some(141));
    finishes(&k, &["clean", "--confirm"]);
    for target in &targets {
        assert!(!target.exists(), "{} is kept", target.display());
    }
}

#[test]
fn a_setup_nobody_reads_saves_the_settings_and_installs_the_skill() {
    let k = Kitchen::new();
    finishes(&k, &["setup", "--yes"]);
    let kr = k.kr_home();
    assert!(kr.join("config.json").is_file(), "the settings");
    assert!(kr.join("standards/working.md").is_file(), "the standards");
    assert!(
        k.root().join("home/.claude/skills/kitchn-rex").exists(),
        "the skill's link"
    );
}

#[test]
fn a_drafter_s_issue_is_recorded_before_it_is_printed() {
    let k = Kitchen::on_github();
    k.start();
    let run = k
        .kitchn(&["issue", "draft", "Show the opening hours"])
        .ok("kitchn issue draft");
    let id = run.stdout.split('\t').next().unwrap_or_default().to_owned();
    let body = k.root().join("body.md");
    std::fs::write(&body, "On the front page.\n").unwrap_or_else(|e| unreachable!("{e}"));
    let body = body.display().to_string();
    let new = [
        "issue",
        "new",
        "--title",
        "Show the opening hours",
        "--body-file",
        &body,
    ];
    k.kitchn_as(&id, &[&new[..], &["--ask"]].concat())
        .ok("the drafter's ask");
    k.kitchn(&["answer", "--by", "owner", "--q", "1", &id, "do all of it"])
        .ok("the owner's answer");

    // Printing is all that is left once it is recorded.
    assert_eq!(unread(k.cmd().env("KR_TASK", &id).args(new)), Some(141));
    let dir = k.kr_home().join("tasks").join(&id);
    let outcome = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|f| std::fs::read_to_string(f.path()).ok())
        .find(|t| t.starts_with("Outcome: created #1001\n"));
    assert!(outcome.is_some(), "no outcome in {}", dir.display());
    assert!(!dir.join("creating.json").exists(), "nothing is in flight");
    assert_eq!(k.gh_writes().len(), 1);
}

#[test]
fn a_sous_chef_that_could_not_be_told_of_an_answer_is_in_the_task_s_feed() {
    let k = Kitchen::new();
    k.start();
    k.sous_ready("shop");
    let (id, block) = asking(&k);
    // Its outbox cannot be written: a file stands where the folder goes.
    let outbox = k.kr_home().join("sous/shop/outbox");
    let _ = std::fs::remove_dir_all(&outbox);
    std::fs::write(&outbox, "").unwrap_or_else(|e| unreachable!("{e}"));

    finishes(
        &k,
        &["answer", "--by", "owner", "--q", "1", &id, "with tax"],
    );
    assert_eq!(k.questions(&id)[0]["answer"], "with tax");
    assert_eq!(typed(&k, &block).matches("(Q1): with tax\n").count(), 1);
    let feed = std::fs::read_to_string(k.kr_home().join("tasks").join(&id).join("activity.jsonl"))
        .unwrap_or_default();
    let kept: Vec<&str> = feed
        .lines()
        .filter(|l| l.contains("the sous-chef was not told"))
        .collect();
    assert_eq!(kept.len(), 1, "{feed}");
    assert!(kept[0].contains("Q1"), "{kept:?}");
}
