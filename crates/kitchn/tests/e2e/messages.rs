//! Messages between sous-chefs: one tells another, which reads it (its
//! agent starts a turn) and replies; each send says what became of it, and
//! a send that cannot go fails with the reason.

use serde_json::{Value, json};

use crate::harness::{Kitchen, wait_for};

/// What was typed into project `name`'s sous-chef pane.
fn typed_into(k: &Kitchen, name: &str) -> String {
    let block = k.sous_of(name)["block"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    k.pane(&block).map_or_default(|p| p.input())
}

/// The id in "… (message <id>)".
fn id_of(line: &str) -> String {
    line.trim()
        .rsplit_once("(message ")
        .and_then(|(_, rest)| rest.strip_suffix(')'))
        .unwrap_or_else(|| unreachable!("no message id in {line:?}"))
        .to_owned()
}

/// The listing of project `name`'s messages.
fn messages(k: &Kitchen, dir: &std::path::Path) -> Vec<Value> {
    let run = k
        .kitchn_in(dir, None, &["souschef", "messages", "--json"])
        .ok("kitchn souschef messages --json");
    serde_json::from_str::<Value>(&run.stdout)
        .ok()
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_else(|| unreachable!("not a list: {}", run.stdout))
}

/// shop's sous-chef replies to message `id`; it reaches mill's, linked to
/// the message, and both listings show it.
fn replies(k: &Kitchen, shop: &std::path::Path, mill: &std::path::Path, id: &str) {
    let pane = k.sous_of("shop")["block"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    // Not from another pane than its own.
    let borrowed = k.kitchn_in(shop, Some("shop-sous"), &["souschef", "reply", id, "x"]);
    assert_ne!(borrowed.code, Some(0));
    assert!(
        borrowed.stderr.contains("is not shop's sous-chef's"),
        "{}",
        borrowed.stderr
    );
    let replied = k
        .kitchn_in_pane(
            shop,
            "shop-sous",
            &pane,
            &["souschef", "reply", id, "Merged this morning.", "--json"],
        )
        .ok("kitchn souschef reply");
    let reply: Value = serde_json::from_str(&replied.stdout)
        .unwrap_or_else(|e| unreachable!("{e}: {}", replied.stdout));
    assert_eq!(reply["replyTo"], id);
    assert_eq!(reply["state"], "read", "mill's agent started a turn on it");
    let reply_id = reply["id"].as_str().unwrap_or_default().to_owned();
    let input = wait_for("the reply in mill's pane", || {
        let input = typed_into(k, "mill");
        input.contains(&reply_id).then_some(input)
    });
    assert!(
        input.contains(&format!(
            "kitchn reply {reply_id} to message {id} from shop's sous-chef: Merged this morning."
        )),
        "{input}"
    );
    let mill_view = messages(k, mill);
    assert_eq!(mill_view[0]["replies"][0], reply_id);
    assert_eq!(mill_view[1]["replyTo"], id);
    let human = k
        .kitchn_in(mill, None, &["souschef", "messages"])
        .ok("kitchn souschef messages");
    assert!(
        human
            .stdout
            .contains(&format!("{id} to shop's sous-chef: read at ")),
        "{}",
        human.stdout
    );
    assert!(
        human.stdout.contains(&format!("  replied: {reply_id}")),
        "{}",
        human.stdout
    );
}

#[test]
fn a_sous_chef_tells_another_which_reads_and_replies() {
    let k = Kitchen::new();
    k.start();
    let mill = k.add_project("mill");
    let shop = k.repo.clone();
    let shop_dir = shop.display().to_string();
    k.sous_ready("shop");
    k.sous_ready("mill");

    // mill's sous-chef tells shop's: it says where it went, with an id.
    let told = k
        .kitchn_in(
            &mill,
            Some("mill-sous"),
            &["souschef", "-C", &shop_dir, "tell", "Is #9 merged?"],
        )
        .ok("kitchn souschef tell");
    assert!(
        told.stdout
            .starts_with("delivered to shop's sous-chef (message "),
        "{}",
        told.stdout
    );
    let id = id_of(&told.stdout);
    let input = wait_for("the message in shop's pane", || {
        let input = typed_into(&k, "shop");
        input.contains(&id).then_some(input)
    });
    assert!(
        input.contains(&format!(
            "kitchn message {id} from mill's sous-chef: Is #9 merged? (reply with:"
        )),
        "{input}"
    );
    let sent = messages(&k, &mill);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0]["id"], id);
    assert_eq!(sent[0]["direction"], "sent");
    // Its agent started a turn on it: the hook marked it read.
    let received = messages(&k, &shop);
    assert_eq!(received[0]["direction"], "received");
    assert_eq!(received[0]["state"], "read");
    assert!(received[0]["readAt"].is_string(), "{received:?}");

    replies(&k, &shop, &mill, &id);

    // Only its receiver replies to a message.
    let mill_pane = k.sous_of("mill")["block"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let stray = k.kitchn_in_pane(
        &mill,
        "mill-sous",
        &mill_pane,
        &["souschef", "reply", &id, "me too"],
    );
    assert_ne!(stray.code, Some(0));
    assert!(
        stray.stderr.contains("only its receiver replies"),
        "{}",
        stray.stderr
    );

    // --json gives the id, project and state.
    let json = k
        .kitchn_in(
            &mill,
            Some("mill-sous"),
            &["souschef", "-C", &shop_dir, "tell", "Thanks.", "--json"],
        )
        .ok("kitchn souschef tell --json");
    let v: Value =
        serde_json::from_str(&json.stdout).unwrap_or_else(|e| unreachable!("{e}: {}", json.stdout));
    assert_eq!(v["project"], "shop");
    assert_eq!(v["state"], "read");
    assert_eq!(v["id"].as_str().map(str::len), Some(6));
}

#[test]
fn a_send_that_cannot_go_fails_with_the_reason() {
    let k = Kitchen::new();
    k.start();
    let shop_dir = k.repo.display().to_string();

    // An off sous-chef: a non-zero exit, the reason and what to do.
    k.kitchn(&["souschef", "off"]).ok("kitchn souschef off");
    let off = k.kitchn(&["souschef", "-C", &shop_dir, "tell", "hello"]);
    assert_ne!(off.code, Some(0));
    assert!(off.stdout.is_empty(), "{}", off.stdout);
    assert!(
        off.stderr
            .contains("shop's sous-chef is off: turn it on with kitchn souschef -C"),
        "{}",
        off.stderr
    );

    // A folder in no project.
    let nowhere = k.root().join("home");
    let none = k.kitchn_in(&nowhere, None, &["souschef", "tell", "hello"]);
    assert_ne!(none.code, Some(0));
    assert!(none.stderr.contains("no project at"), "{}", none.stderr);

    // A KR_TASK kitchn does not know is no one's authority.
    k.kitchn(&["souschef", "on"]).ok("kitchn souschef on");
    let ghost = k.kitchn_as("ghost-i1", &["souschef", "tell", "hello"]);
    assert_ne!(ghost.code, Some(0));
    assert!(
        ghost.stderr.contains("names no task kitchn knows"),
        "{}",
        ghost.stderr
    );
}

#[test]
fn a_plan_with_a_long_goal_is_named_to_the_watcher_by_its_first_line() {
    let k = Kitchen::new();
    k.start();
    k.agents(&json!([{"when": "# Gardener brief", "do": [{"status": "idle"}]}]));
    let goal = format!(
        "Export orders as CSV\n\n{}",
        "With a header row. ".repeat(140)
    );
    let run = k
        .kitchn(&["plan", "--research", "none", &goal])
        .ok("kitchn plan");
    let id = run.stdout.split('\t').next().unwrap_or_default().to_owned();
    // What the watcher names its events from.
    let seen = k
        .watcher_kitchn(None, &["status", "--json", "--record", &id])
        .ok("kitchn status --json --record");
    let tasks: Value = serde_json::from_str(&seen.stdout).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(tasks[0]["id"], id);
    assert_eq!(tasks[0]["short_name"], "plan Export orders as CSV…");
    assert_eq!(
        k.task(&id)["goal"],
        goal.trim(),
        "the record keeps it whole"
    );
}

#[test]
fn the_watchers_events_reach_the_sous_chef_as_kitchns_own_line() {
    let k = Kitchen::new();
    k.start();
    let shop_dir = k.repo.display().to_string();
    k.sous_ready("shop");

    // A task cannot speak as kitchn, even with the watcher's marker, and
    // nothing without the marker can either.
    let notice = ["souschef", "notice", "-C", &shop_dir, "--from", "watcher"];
    let forged = k.watcher_kitchn(Some("shop-sous"), &[&notice[..], &["forged"]].concat());
    assert_ne!(forged.code, Some(0));
    assert!(
        forged
            .stderr
            .contains("task shop-sous cannot speak as kitchn"),
        "{}",
        forged.stderr
    );
    let unmarked = k.kitchn(&[&notice[..], &["unmarked"]].concat());
    assert_ne!(unmarked.code, Some(0));
    assert!(
        unmarked
            .stderr
            .contains("only kitchn's watcher sends its notices"),
        "{}",
        unmarked.stderr
    );

    // As the watcher runs it: no KR_TASK, its marker, kitchn's own line.
    let line = "kitchn events: inspection of shop-i9 started";
    k.watcher_kitchn(None, &[&notice[..], &[line]].concat())
        .ok("kitchn souschef notice");
    let input = wait_for("the events in shop's pane", || {
        let input = typed_into(&k, "shop");
        input.contains(line).then_some(input)
    });
    assert!(
        input.lines().any(|l| l.trim_end() == line),
        "not typed as written: {input}"
    );
    assert!(!input.contains("kitchn message"), "{input}");
    assert!(!input.contains("from the owner"), "{input}");
    assert!(
        !input.contains("forged") && !input.contains("unmarked"),
        "{input}"
    );
    // Not a message: nothing in the ledger to reply to.
    assert_eq!(messages(&k, &k.repo), [] as [Value; 0]);

    // A source kitchn does not have is refused.
    let owner = k.watcher_kitchn(
        None,
        &[
            "souschef", "notice", "-C", &shop_dir, "--from", "owner", "x",
        ],
    );
    assert_ne!(owner.code, Some(0));
    assert!(
        owner.stderr.contains("is not a kitchn source"),
        "{}",
        owner.stderr
    );
}
