//! Panes on another Rex server than the default one: an agent alive there
//! is told in its pane, whichever server the caller speaks to; one that is
//! gone is reopened; a server that does not answer is no word that its
//! panes are gone, so no cook or sous-chef is started beside one there; and
//! a start whose answer was lost is adopted from any server. A house from
//! before kitchn kept its panes' servers records them itself, on its first
//! command.

use serde_json::json;

use crate::harness::{Kitchen, Run, output_within, wait_for};

/// A second Rex server. Its panes inherit an environment that does not name
/// it, as those of a server started from another server's pane do not.
const SECOND: &str = "unix:///second/rex.sock";

/// What the cook asks.
const QUESTION: &str = "How many cents does free shipping start at?";

/// Agents whose cook asks [`QUESTION`].
fn asking(k: &Kitchen) {
    k.agents(&json!([{"when": "Add free shipping", "do": [
        {"kitchn": ["ask", QUESTION, "--option", "5000", "--option", "10000",
                    "--recommend", "1", "--action", "decision"]},
        {"status": "idle"}
    ]}]));
}

/// The sous-chef's pane.
fn sous_block(k: &Kitchen) -> String {
    k.sous()["block"].as_str().unwrap_or_default().to_owned()
}

/// Fails unless the cook's question is typed into the sous-chef's pane
/// `block`, which stays the recorded one.
fn asked_in(k: &Kitchen, block: &str) {
    wait_for("the question in the sous-chef's pane", || {
        k.pane(block)?.input().contains(QUESTION).then_some(())
    });
    assert_eq!(sous_block(k), block, "the live sous-chef was reopened");
}

#[test]
fn a_question_reaches_a_live_sous_chef_on_another_server() {
    let k = Kitchen::new();
    asking(&k);
    k.kitchn_on(SECOND, &["new"]).ok("kitchn new");
    let sous = sous_block(&k);
    assert_eq!(k.server_of(&sous).as_deref(), Some(SECOND));
    k.sous_ready("shop");

    k.kitchn_on(SECOND, &["cook", "Add free shipping to the cart"])
        .ok("kitchn cook");
    asked_in(&k, &sous);
}

#[test]
fn a_caller_on_the_default_server_sees_a_sous_chef_on_another() {
    let k = Kitchen::new();
    asking(&k);
    k.kitchn_on(SECOND, &["new"]).ok("kitchn new");
    let sous = sous_block(&k);
    k.sous_ready("shop");

    // The cook runs on the default server, its sous-chef on the other one.
    let (_, cook, _) = k.cook("Add free shipping to the cart");
    assert_ne!(k.server_of(&cook).as_deref(), Some(SECOND));
    asked_in(&k, &sous);

    // Closed there, it is gone for a caller here too, and reopened.
    k.close_pane(&sous);
    k.kitchn(&["souschef", "ensure", "--all"])
        .ok("kitchn souschef ensure --all");
    let reopened = sous_block(&k);
    assert_ne!(reopened, sous);
    assert!(k.pane(&reopened).is_some());
}

#[test]
fn a_stopped_server_is_no_word_that_its_sous_chef_is_gone() {
    let k = Kitchen::new();
    k.kitchn_on(SECOND, &["new"]).ok("kitchn new");
    let sous = sous_block(&k);
    k.sous_ready("shop");

    k.stop_server(SECOND);
    k.kitchn(&["souschef", "ensure", "--all"])
        .ok("kitchn souschef ensure --all");
    assert_eq!(
        sous_block(&k),
        sous,
        "reopened beside one that may be alive"
    );

    // The owner is told which server, and how to go on without it.
    let run = k.kitchn(&["souschef", "ensure"]);
    assert_ne!(run.code, Some(0), "{}", run.stdout);
    assert!(run.stderr.contains(SECOND), "{}", run.stderr);
    assert!(run.stderr.contains("pane-servers"), "{}", run.stderr);
}

#[test]
fn a_cook_on_a_stopped_server_is_not_reopened() {
    let k = Kitchen::new();
    k.kitchn_on(SECOND, &["new"]).ok("kitchn new");
    k.kitchn_on(SECOND, &["cook", "Tidy the footer"])
        .ok("kitchn cook");
    k.settle();
    let cook = k
        .panes_labelled("cook: ")
        .pop()
        .unwrap_or_else(|| unreachable!("no cook pane"));
    let id = read_task_in(&k, &cook.block);
    let panes = k.panes().len();

    k.stop_server(SECOND);
    let run = k.kitchn(&["reopen", &id]);
    assert_ne!(run.code, Some(0), "{}", run.stdout);
    assert!(run.stderr.contains(SECOND), "{}", run.stderr);
    assert_eq!(
        k.panes().len(),
        panes,
        "opened beside one that may be alive"
    );
    assert_eq!(k.task(&id)["block"], cook.block.as_str());
}

/// The task whose pane is `block`.
fn read_task_in(k: &Kitchen, block: &str) -> String {
    let tasks = k.kr_home().join("tasks");
    std::fs::read_dir(tasks)
        .unwrap_or_else(|e| unreachable!("{e}"))
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .find(|id| k.task(id)["block"] == block)
        .unwrap_or_else(|| unreachable!("no task in {block}"))
}

#[test]
fn a_sous_chef_whose_open_lost_its_answer_is_adopted_from_another_server() {
    let k = Kitchen::new();
    // Rex opens the pane, but its answer names none, nor can it be listed.
    k.lose_answer("new");
    let started = k.kitchn_on(SECOND, &["new"]);
    assert_ne!(started.code, Some(0), "{}", started.stdout);
    assert!(k.sous()["block"].is_null(), "{}", k.sous());
    k.answer_again();
    let sous = k.panes_labelled("sous-chef");
    assert_eq!(sous.len(), 1);

    // The retry comes from the default server: it finds that pane.
    k.kitchn(&["souschef", "ensure"])
        .ok("kitchn souschef ensure");
    assert_eq!(sous_block(&k), sous[0].block);
    assert_eq!(k.server_of(&sous[0].block).as_deref(), Some(SECOND));
    let record = k
        .kr_home()
        .join("pane-servers")
        .join(sous[0].block.trim_start_matches("block:"));
    let record = std::fs::read_to_string(record);
    assert_eq!(record.ok().as_deref(), Some(SECOND));
    assert_eq!(k.panes_labelled("sous-chef").len(), 1);
}

#[test]
fn a_start_recorded_on_no_server_opens_no_second_sous_chef() {
    let k = Kitchen::new();
    k.lose_answer("new");
    let started = k.kitchn_on(SECOND, &["new"]);
    assert_ne!(started.code, Some(0), "{}", started.stdout);
    k.answer_again();
    let path = k.kr_home().join("sous/shop/meta.json");
    let mut meta = k.sous();
    assert_eq!(meta["starting_on"], SECOND);
    meta["starting_on"] = "-bad".into();
    std::fs::write(&path, meta.to_string()).unwrap_or_else(|e| unreachable!("{e}"));

    let run = k.kitchn(&["souschef", "ensure"]);
    assert_ne!(run.code, Some(0), "{}", run.stdout);
    assert!(run.stderr.contains("-bad"), "{}", run.stderr);
    assert_eq!(k.panes_labelled("sous-chef").len(), 1);
}

/// Fails unless kitchn recorded that the default server lacks `block`.
fn assert_absent(k: &Kitchen, block: &str) {
    let record = record_of(k, block).unwrap_or_default();
    assert_eq!(record, "absent\nunix:///default/rex.sock");
}

/// What kitchn recorded of the pane `block`.
fn record_of(k: &Kitchen, block: &str) -> Option<String> {
    let id = block.trim_start_matches("block:");
    std::fs::read_to_string(k.kr_home().join("pane-servers").join(id)).ok()
}

/// Shows kitchn the kitchen's processes alone where macOS lists them with
/// their environment: an idle shell of whoever runs the tests hides its own,
/// and would leave every pane unknown.
fn see_own_processes(k: &Kitchen) {
    let root = k.root();
    k.fake_program(
        "ps",
        &format!(
            "case \"$*\" in *tty=,command=*) /bin/ps \"$@\" | grep -F '{}'; exit;; esac\nexec /bin/ps \"$@\"",
            root.display()
        ),
    );
}

/// A house as an older kitchn left it, with no record of its panes' servers.
struct Older {
    /// The cook with a question to answer, open on the default server.
    open: String,
    open_pane: String,
    closed_pane: String,
    /// A cook's pane on [`SECOND`].
    elsewhere: String,
}

fn older_house(k: &Kitchen) -> Older {
    asking(k);
    k.start();
    let (open, open_pane, _) = k.cook("Add free shipping to the cart");
    wait_for("the cook's question", || {
        (!k.questions(&open).is_empty()).then_some(())
    });
    let (_, closed_pane, _) = k.cook("Tidy the footer");
    k.kitchn_on(SECOND, &["cook", "Sort the menu"])
        .ok("kitchn cook");
    k.settle();
    let elsewhere = k
        .panes_labelled("cook: ")
        .into_iter()
        .find(|p| k.server_of(&p.block).as_deref() == Some(SECOND))
        .unwrap_or_else(|| unreachable!("no cook on the second server"))
        .block;
    // As an older kitchn left it: no record of any pane's server, and
    // nothing of kitchn's running to make one first.
    k.stop_watcher();
    k.close_pane(&closed_pane);
    k.settle();
    std::fs::remove_dir_all(k.kr_home().join("pane-servers"))
        .unwrap_or_else(|e| unreachable!("{e}"));
    see_own_processes(k);
    Older {
        open,
        open_pane,
        closed_pane,
        elsewhere,
    }
}

#[test]
fn a_house_from_before_the_records_converts_on_the_owners_first_answer() {
    let k = Kitchen::new();
    let Older {
        open,
        open_pane,
        closed_pane,
        elsewhere,
    } = older_house(&k);
    let alive = k.on_terminal_in(&elsewhere);

    // What asks about no pane does not wait for the records.
    k.kitchn(&["redact"]).ok("kitchn redact");
    k.kitchn(&["tab-exec", "--", "true"]).ok("kitchn tab-exec");
    assert!(!k.kr_home().join("pane-servers").exists());

    k.kitchn(&["answer", "--by", "owner", "--q", "1", &open, "5000"])
        .ok("the owner's first answer");
    assert_eq!(k.questions(&open)[0]["answer"], "5000");
    let default = "unix:///default/rex.sock";
    assert_eq!(record_of(&k, &open_pane).as_deref(), Some(default));
    assert_absent(&k, &closed_pane);
    assert_eq!(
        record_of(&k, &elsewhere),
        None,
        "alive, on a server not known"
    );
    let log = std::fs::read_to_string(k.kr_home().join("watch.log")).unwrap_or_default();
    assert!(
        log.contains("recorded the Rex server of older panes:") && log.contains("1 not known"),
        "{log}"
    );

    // A command on its server records it.
    k.kitchn_on(SECOND, &["status"]).ok("kitchn status");
    assert_eq!(record_of(&k, &elsewhere).as_deref(), Some(SECOND));
    drop(alive);
}

#[test]
fn nobody_answers_as_the_owner_while_a_workers_processes_cannot_be_seen() {
    let k = Kitchen::new();
    let house = older_house(&k);
    let alive = k.on_terminal_in(&house.elsewhere);
    // The list of processes with their terminals fails; the one of their
    // parents still comes.
    k.fake_program(
        "ps",
        "case \"$*\" in *tty=*) exit 1;; esac\nexec /bin/ps \"$@\"",
    );
    let answer = ["answer", "--by", "owner", "--q", "1", &house.open, "5000"];
    // As a worker that cleared its KR_TASK and REX_BLOCK would.
    for args in [&answer[..], &["pause", &house.open]] {
        let run = Run::from(&output_within(k.cmd().env_remove("REX_BLOCK").args(args)));
        assert_ne!(run.code, Some(0), "{}", run.stdout);
        assert!(
            run.stderr.contains("cannot tell who is calling"),
            "{}",
            run.stderr
        );
    }
    assert!(k.questions(&house.open)[0]["answer"].is_null());
    for pane in [&house.closed_pane, &house.elsewhere] {
        assert_eq!(record_of(&k, pane), None, "closed without proof");
    }

    // Seen again, the owner's answer goes through.
    see_own_processes(&k);
    k.kitchn(&answer).ok("the owner's answer");
    assert_eq!(k.questions(&house.open)[0]["answer"], "5000");
    assert_absent(&k, &house.closed_pane);
    drop(alive);
}
