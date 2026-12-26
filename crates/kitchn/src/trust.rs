//! Which folders the agents may trust for the owner.
//!
//! Claude Code and Codex ask, the first time they run in a folder, whether
//! to trust it, and wait. Running `kitchn new` in a folder is the owner's
//! yes: kitchn keeps the folder in its house ([`tell`]) and accepts that
//! prompt for the sous-chef and the cooks it starts there, by its own keys,
//! so the agent saves the decision itself. The prompt must name that very
//! folder; any other folder, and any other prompt, is left to the owner.
//!
//! Trusting a main checkout covers its linked worktrees, where cooks work.
//! The agents' own settings are only read, to know who trusts a folder
//! already: a missing or unreadable file means not trusted, never an error.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use kitchn_core::{ActivityKind, Agent, BlockId, Config, Home, Post, Rex as _, RexCli, TaskMeta};
use serde::{Deserialize, Serialize};

use crate::pane_lock::PaneLock;
use crate::screen::{Showing, TrustAsked};
use crate::sous::Sous;

/// Where the agents keep their per-folder trust.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustFiles {
    /// Claude Code's `~/.claude.json`.
    pub claude: PathBuf,
    /// Codex's `config.toml`: `$CODEX_HOME/config.toml`, else
    /// `~/.codex/config.toml`.
    pub codex: PathBuf,
}

impl TrustFiles {
    /// The files of the user running kitchn; `None` without a home.
    pub fn from_env() -> Option<Self> {
        let home = PathBuf::from(std::env::var_os("HOME")?);
        let codex_home =
            std::env::var_os("CODEX_HOME").map_or_else(|| home.join(".codex"), PathBuf::from);
        Some(Self {
            claude: home.join(".claude.json"),
            codex: codex_home.join("config.toml"),
        })
    }

    /// Whether `agent` trusts the folder `root`.
    #[must_use]
    pub fn trusts(&self, agent: Agent, root: &Path) -> bool {
        let Some(key) = root.to_str() else {
            return false;
        };
        match agent {
            Agent::Claude => fs::read_to_string(&self.claude)
                .ok()
                .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
                .and_then(|v| {
                    v.get("projects")?
                        .get(key)?
                        .get("hasTrustDialogAccepted")?
                        .as_bool()
                })
                .unwrap_or(false),
            Agent::Codex => fs::read_to_string(&self.codex)
                .ok()
                .and_then(|t| toml::from_str::<toml::Table>(&t).ok())
                .is_some_and(|t| {
                    t.get("projects")
                        .and_then(|p| p.get(key))
                        .and_then(|p| p.get("trust_level"))
                        .and_then(toml::Value::as_str)
                        == Some("trusted")
                }),
        }
    }
}

/// The agents a project's stations use: each post's, for an inspector
/// left unset the agent other than the cook's (it checks the cook's work),
/// and for a quick station left unset the cook's (it serves the cook).
#[must_use]
pub fn station_agents(config: &Config) -> Vec<Agent> {
    let cook = config.cook_agent();
    let used: Vec<Agent> = Post::ALL
        .iter()
        .map(|post| {
            let unset = if *post == Post::Inspector {
                cook.other()
            } else {
                cook
            };
            config.station(*post).0.unwrap_or(unset)
        })
        .collect();
    [Agent::Claude, Agent::Codex]
        .into_iter()
        .filter(|a| used.contains(a))
        .collect()
}

/// What `kitchn new` says for each of `agents` that does not trust `root`
/// yet; `told`, whether kitchn accepts their prompts there.
#[must_use]
pub fn untrusted_lines(
    files: &TrustFiles,
    agents: &[Agent],
    root: &Path,
    told: bool,
) -> Vec<String> {
    agents
        .iter()
        .filter(|a| !files.trusts(**a, root))
        .map(|a| {
            let root = root.display();
            if told {
                format!(
                    "{a} does not trust {root} yet: kitchn accepts its trust prompt for this folder, as you ran kitchn new for it; that covers every kitchn worktree of this repository."
                )
            } else {
                format!(
                    "{a} does not trust {root} yet: run kitchn new there yourself and kitchn accepts its trust prompt."
                )
            }
        })
        .collect()
}

/// The folders the owner told kitchn to use, under the house.
const TOLD: &str = "trusted-folders.json";

/// How long an agent that just started is watched for its trust prompt; it
/// asks before it draws its own prompt.
pub const START_WAIT: Duration = Duration::from_secs(20);

/// How long its trust prompt takes to be answered, once it shows.
const ANSWER_WAIT: Duration = Duration::from_secs(10);

/// Between two looks at the pane.
const LOOK: Duration = Duration::from_millis(250);

/// The folders the owner ran `kitchn new` for: main checkouts and
/// workspaces, by real path. Only these are ever trusted for the owner.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Told {
    folders: BTreeSet<PathBuf>,
}

impl Told {
    fn read(home: &Home) -> Result<Self> {
        let path = home.root().join(TOLD);
        match fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text)
                .with_context(|| format!("{} is not kitchn's list of folders", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }
}

/// The main checkout of `root` (itself, when it is none), by real path: the
/// folder the agents keep their trust under.
fn trusted_root(root: &Path) -> PathBuf {
    let main = crate::workspace::main_checkout(root);
    fs::canonicalize(&main).unwrap_or(main)
}

/// Records that the owner told kitchn to use `folders`.
///
/// # Errors
/// When the list cannot be read or written.
pub fn tell(home: &Home, folders: &[&Path]) -> Result<()> {
    let _held = home.lock()?;
    let mut told = Told::read(home)?;
    let before = told.folders.len();
    told.folders.extend(folders.iter().map(|f| trusted_root(f)));
    if told.folders.len() == before {
        return Ok(());
    }
    let path = home.root().join(TOLD);
    let tmp = path.with_extension("json.tmp");
    kitchn_core::private::write(&tmp, serde_json::to_string_pretty(&told)?)
        .with_context(|| format!("writing {}", tmp.display()))?;
    fs::rename(&tmp, &path).with_context(|| format!("writing {}", path.display()))
}

/// What came of an agent's trust prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
enum Came {
    /// It showed none.
    NotAsked,
    /// Accepted: the prompt is gone.
    Accepted,
    /// It names another folder: left to the owner.
    Another,
    /// Still there after the keys: left to the owner.
    Unanswered,
}

/// Whether a yes to `asked` trusts `folder`, a real path, and nothing else.
/// Both are compared as whole real paths. Where a line break leaves two
/// readings that both exist, kitchn cannot tell which is meant: no.
fn is_for(asked: &TrustAsked, folder: &Path) -> bool {
    let mut real: Vec<PathBuf> = asked
        .readings()
        .iter()
        .filter_map(|r| fs::canonicalize(r).ok())
        .collect();
    real.sort();
    real.dedup();
    matches!(real.as_slice(), [only] if only == folder)
}

/// Accepts the trust prompt `block`'s agent shows within `patience`, when
/// it asks about `folder` and nothing else. The caller holds the pane.
/// Enter is pressed once, and only on a screen that shows yes selected.
fn answer(
    _pane: &PaneLock,
    rex: &RexCli,
    block: &BlockId,
    folder: &Path,
    patience: Duration,
) -> kitchn_core::Result<Came> {
    let mut until = Instant::now() + patience;
    let (mut seen, mut moved, mut entered) = (false, false, false);
    loop {
        let Some(screen) = rex.screen_tail(block, crate::screen::LINES)? else {
            return Ok(if seen {
                Came::Unanswered
            } else {
                Came::NotAsked
            });
        };
        match crate::screen::trust_asked(&screen) {
            Some(asked) => {
                if !is_for(&asked, folder) {
                    return Ok(Came::Another);
                }
                if !seen {
                    seen = true;
                    until = Instant::now() + ANSWER_WAIT;
                }
                if asked.yes_selected && !entered {
                    entered = true;
                    rex.press_enter(block)?;
                } else if !asked.yes_selected && !moved {
                    // Once: a second one on a screen not redrawn yet would
                    // move past it.
                    moved = true;
                    rex.press_down(block)?;
                }
            }
            None if entered => return Ok(Came::Accepted),
            None => match crate::screen::read(rex, block, &screen)? {
                Some(Showing::Prompt | Showing::Draft(_) | Showing::Dialog(_)) | None => {
                    return Ok(Came::NotAsked);
                }
                Some(Showing::Unknown) => {}
            },
        }
        if Instant::now() >= until {
            return Ok(if seen {
                Came::Unanswered
            } else {
                Came::NotAsked
            });
        }
        std::thread::sleep(LOOK);
    }
}

/// An agent just started, or found open, in a pane.
struct Started<'a> {
    agent: Agent,
    block: &'a BlockId,
    /// The checkout or workspace it works for.
    root: &'a Path,
    patience: Duration,
}

/// Accepts the agent's trust prompt when the owner told kitchn to use its
/// folder; the line that says what came of it, `None` when there is
/// nothing to say.
fn accept(
    home: &Home,
    rex: &RexCli,
    files: &TrustFiles,
    pane: Option<&PaneLock>,
    started: &Started<'_>,
) -> Result<Option<String>> {
    let Started {
        agent,
        block,
        root,
        patience,
    } = *started;
    let folder = trusted_root(root);
    if files.trusts(agent, &folder) {
        return Ok(None);
    }
    let at = folder.display();
    if !Told::read(home)?.folders.contains(&folder) {
        return Ok((!patience.is_zero()).then(|| {
            format!(
                "{agent} does not trust {at}: if it asks, answer in its tab, or run kitchn new there and kitchn accepts for you"
            )
        }));
    }
    let taken;
    let pane = if let Some(pane) = pane {
        pane
    } else {
        let Some(lock) = PaneLock::take(home, block)? else {
            return Ok(None);
        };
        taken = lock;
        &taken
    };
    Ok(match answer(pane, rex, block, &folder, patience)? {
        Came::NotAsked => None,
        Came::Accepted => Some(format!(
            "{agent} asked to trust {at}: accepted, as you ran kitchn new for it"
        )),
        Came::Another => Some(format!(
            "{agent} asks to trust a folder other than {at}: answer in its tab"
        )),
        Came::Unanswered => Some(format!(
            "{agent} asks to trust {at} and did not take kitchn's yes: answer in its tab"
        )),
    })
}

/// Says `came` on standard error; the line for the activity, if any. A
/// prompt kitchn could not read or answer stays for the owner, so it never
/// fails the start it follows.
fn said(came: Result<Option<String>>) -> Option<String> {
    match came {
        Ok(line) => {
            let line = line?;
            eprintln!("{line}");
            Some(line)
        }
        Err(e) => {
            eprintln!(
                "warning: its trust prompt was not looked at: {}",
                crate::human::short(&e)
            );
            None
        }
    }
}

/// Accepts the trust prompt of `meta`'s agent, just started in the pane
/// recorded with it. Waits for the agent to start, so not for a caller
/// holding the house.
pub fn accept_for_task(home: &Home, rex: &RexCli, meta: &TaskMeta) {
    accept_in(home, rex, meta, None, START_WAIT);
}

/// [`accept_for_task`] for a caller that holds the agent's `pane`, watched
/// for `patience`.
pub fn accept_in(
    home: &Home,
    rex: &RexCli,
    meta: &TaskMeta,
    pane: Option<&PaneLock>,
    patience: Duration,
) {
    let (Some(files), Some(block)) = (TrustFiles::from_env(), meta.block.as_ref()) else {
        return;
    };
    let started = Started {
        agent: meta.agent,
        block,
        root: &meta.root,
        patience,
    };
    if let Some(line) = said(accept(home, rex, &files, pane, &started)) {
        crate::activity::note(home, meta, ActivityKind::Event, &line);
    }
}

/// [`accept_for_task`] for the sous-chef `sous`, watched for `patience`:
/// none for one already open, whose prompt shows by now if it has one.
pub fn accept_for_sous(home: &Home, rex: &RexCli, sous: &Sous<'_>, patience: Duration) {
    let (Some(files), Some(meta)) = (TrustFiles::from_env(), sous.meta()) else {
        return;
    };
    let Some(block) = meta.block.as_ref() else {
        return;
    };
    let started = Started {
        agent: meta.agent.unwrap_or(Agent::Claude),
        block,
        root: &meta.root,
        patience,
    };
    if let Some(line) = said(accept(home, rex, &files, None, &started)) {
        crate::keepalive::note(home, sous.name(), ActivityKind::Event, &line);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(dir: &Path) -> TrustFiles {
        TrustFiles {
            claude: dir.join(".claude.json"),
            codex: dir.join("config.toml"),
        }
    }

    fn write(path: &Path, text: &str) {
        fs::write(path, text).unwrap_or_else(|e| unreachable!("{e}"));
    }

    const ROOT: &str = "/src/shop";

    #[test]
    fn claude_trust_is_read_from_its_projects() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let f = files(tmp.path());
        let root = Path::new(ROOT);
        // Missing file.
        assert!(!f.trusts(Agent::Claude, root));
        write(
            &f.claude,
            r#"{"projects":{"/src/shop":{"hasTrustDialogAccepted":true},"/src/other":{"hasTrustDialogAccepted":false}}}"#,
        );
        assert!(f.trusts(Agent::Claude, root));
        assert!(!f.trusts(Agent::Claude, Path::new("/src/other")));
        // Another folder's trust, even a parent's, does not count.
        assert!(!f.trusts(Agent::Claude, Path::new("/src")));
        write(
            &f.claude,
            r#"{"projects":{"/src/shop":{"hasTrustDialogAccepted":"#,
        );
        assert!(!f.trusts(Agent::Claude, root));
    }

    #[test]
    fn codex_trust_is_read_from_its_projects() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let f = files(tmp.path());
        let root = Path::new(ROOT);
        assert!(!f.trusts(Agent::Codex, root));
        write(
            &f.codex,
            "[tui]\nx = 1\n\n[projects.\"/src/shop\"]\ntrust_level = \"trusted\"\n\n[projects.\"/src/other\"]\ntrust_level = \"untrusted\"\n",
        );
        assert!(f.trusts(Agent::Codex, root));
        assert!(!f.trusts(Agent::Codex, Path::new("/src/other")));
        assert!(!f.trusts(Agent::Codex, Path::new("/src/none")));
        write(&f.codex, "[projects.\"/src/shop\"\ntrust_level = ");
        assert!(!f.trusts(Agent::Codex, root));
    }

    #[test]
    fn only_untrusting_agents_get_a_line() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let f = files(tmp.path());
        let root = Path::new(ROOT);
        write(
            &f.claude,
            r#"{"projects":{"/src/shop":{"hasTrustDialogAccepted":true}}}"#,
        );
        assert_eq!(
            untrusted_lines(&f, &[Agent::Claude, Agent::Codex], root, true),
            [
                "codex does not trust /src/shop yet: kitchn accepts its trust prompt for this folder, as you ran kitchn new for it; that covers every kitchn worktree of this repository."
            ]
        );
        assert_eq!(
            untrusted_lines(&f, &[Agent::Codex], root, false),
            [
                "codex does not trust /src/shop yet: run kitchn new there yourself and kitchn accepts its trust prompt."
            ]
        );
        assert_eq!(
            untrusted_lines(&f, &[Agent::Claude], root, true),
            [] as [String; 0]
        );
        assert_eq!(untrusted_lines(&f, &[], root, true), [] as [String; 0]);
    }

    #[test]
    fn station_agents_cover_every_post_and_the_inspector() {
        // Defaults: claude everywhere but the expediter (codex).
        assert_eq!(
            station_agents(&Config::default()),
            [Agent::Claude, Agent::Codex]
        );
        // Every post on claude, inspector included: codex is not used.
        let mut c = Config::default();
        for post in Post::ALL {
            c.stations.get_mut(post).agent = Some(Agent::Claude);
        }
        assert_eq!(station_agents(&c), [Agent::Claude]);
        // An unset inspector takes the agent other than the cook's.
        c.stations.inspector.agent = None;
        assert_eq!(station_agents(&c), [Agent::Claude, Agent::Codex]);
    }

    const ASKED: &str = include_str!("../tests/fixtures/screens/claude-trust.txt");
    const CODEX_ASKED: &str =
        include_str!("../../kitchn-core/tests/fixtures/screens/codex-trust.txt");
    const PERMISSION: &str = include_str!("../tests/fixtures/dialogs/claude-permission.txt");

    fn ok<T, E: std::fmt::Display>(r: std::result::Result<T, E>) -> T {
        r.unwrap_or_else(|e| unreachable!("{e:#}"))
    }

    /// A house, the folder `shop` in it, and a fake `rex` whose pane shows
    /// `asked` about `named`: down selects its second option, enter puts
    /// `after` in its place.
    struct Scene {
        tmp: tempfile::TempDir,
        home: Home,
        rex: RexCli,
        shop: PathBuf,
    }

    fn scene(asked: &str, placeholder: &str, named: Option<&Path>, after: &str) -> Scene {
        let tmp = ok(tempfile::tempdir());
        let dir = ok(fs::canonicalize(tmp.path()));
        let shop = dir.join("shop");
        ok(fs::create_dir_all(&shop));
        let named = named.unwrap_or(&shop).display().to_string();
        let asked = asked.replace(placeholder, &named);
        let at = |name: &str| dir.join(name).display().to_string();
        ok(fs::write(at("screen"), &asked));
        let moved = asked
            .replace(" ❯ No, exit", "   No, exit")
            .replace("   Yes, I trust", " ❯ Yes, I trust");
        ok(fs::write(at("moved"), moved));
        ok(fs::write(at("after"), after));
        let rex = crate::test_rex::script(
            &dir,
            &format!(
                "  capture*) cat '{0}'; exit 0 ;;\n  send-key*down) cp '{1}' '{0}'; exit 0 ;;\n  send-key*enter) cp '{2}' '{0}'; exit 0 ;;\n  *) exit 0 ;;",
                at("screen"),
                at("moved"),
                at("after"),
            ),
        );
        Scene {
            home: Home::new(dir.join("home")),
            rex,
            shop,
            tmp,
        }
    }

    impl Scene {
        fn accept(&self, agent: Agent, patience: Duration) -> Option<String> {
            let block = ok(BlockId::new("block:1"));
            let started = Started {
                agent,
                block: &block,
                root: &self.shop,
                patience,
            };
            let files = files(self.tmp.path());
            ok(accept(&self.home, &self.rex, &files, None, &started))
        }

        fn keys(&self) -> Vec<String> {
            crate::test_rex::calls(self.tmp.path())
                .lines()
                .filter(|l| l.starts_with("send"))
                .filter_map(|l| l.rsplit(' ').next().map(str::to_owned))
                .collect()
        }
    }

    #[test]
    fn each_agent_s_prompt_is_accepted_in_a_folder_told() {
        for (agent, asked, placeholder, keys) in [
            (Agent::Claude, ASKED, "/tmp/acme", vec!["down", "enter"]),
            (Agent::Codex, CODEX_ASKED, "/work/repo", vec!["enter"]),
        ] {
            let s = scene(asked, placeholder, None, crate::test_rex::PROMPT);
            ok(tell(&s.home, &[&s.shop]));
            let said = s.accept(agent, START_WAIT).unwrap_or_default();
            assert!(said.contains(": accepted, as you ran kitchn new"), "{said}");
            assert_eq!(s.keys(), keys, "{agent}");
        }
    }

    #[test]
    fn a_folder_never_told_gets_no_key() {
        let s = scene(ASKED, "/tmp/acme", None, "");
        let said = s.accept(Agent::Claude, START_WAIT).unwrap_or_default();
        assert!(said.contains("run kitchn new there"), "{said}");
        // Told of a folder above or beside it is not told of it.
        let parent = s.shop.parent().unwrap_or_else(|| unreachable!());
        ok(tell(&s.home, &[parent]));
        assert_eq!(s.accept(Agent::Claude, Duration::ZERO), None);
        // A list that cannot be read tells nothing.
        ok(fs::write(s.home.root().join(TOLD), "{"));
        assert!(Told::read(&s.home).is_err());
        assert!(tell(&s.home, &[&s.shop]).is_err());
        assert_eq!(s.keys(), [] as [String; 0]);
    }

    #[test]
    fn a_prompt_about_another_folder_or_another_question_gets_no_key() {
        let other = scene(ASKED, "/tmp/acme", Some(Path::new("/src/other")), "");
        ok(tell(&other.home, &[&other.shop]));
        let said = other.accept(Agent::Claude, START_WAIT).unwrap_or_default();
        assert!(said.contains("a folder other than"), "{said}");
        assert_eq!(other.keys(), [] as [String; 0]);
        for screen in [PERMISSION, crate::test_rex::PROMPT] {
            let s = scene(screen, "/tmp/acme", None, "");
            ok(tell(&s.home, &[&s.shop]));
            assert_eq!(s.accept(Agent::Claude, START_WAIT), None);
            assert!(s.keys().is_empty(), "{screen}");
        }
    }

    #[test]
    fn a_shaded_prompt_ends_the_wait_for_a_question_at_the_first_look() {
        let s = scene(
            include_str!("../tests/fixtures/screens/codex-prompt-shaded.txt"),
            "/work/repo",
            None,
            "",
        );
        ok(tell(&s.home, &[&s.shop]));
        let vt = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/screens/codex-prompt-shaded.vt"
        );
        let rex = crate::test_rex::script(
            s.tmp.path(),
            &format!(
                "  capture*vt) cat '{vt}'; exit 0 ;;\n  capture*) cat '{}'; exit 0 ;;",
                s.tmp.path().join("screen").display()
            ),
        );
        let s = Scene { rex, ..s };
        assert_eq!(s.accept(Agent::Codex, Duration::from_secs(2)), None);
        let looks = crate::test_rex::calls(s.tmp.path());
        assert_eq!(looks.matches("capture").count(), 2, "{looks}");
    }

    #[test]
    fn a_folder_trusted_already_is_not_looked_at() {
        let s = scene(ASKED, "/tmp/acme", None, "");
        ok(tell(&s.home, &[&s.shop]));
        let trusted = serde_json::json!({"projects": {(s.shop.display().to_string()): {"hasTrustDialogAccepted": true}}});
        ok(fs::write(
            s.tmp.path().join(".claude.json"),
            trusted.to_string(),
        ));
        assert_eq!(s.accept(Agent::Claude, START_WAIT), None);
        assert_eq!(crate::test_rex::calls(s.tmp.path()), "");
    }

    #[test]
    fn telling_a_folder_twice_keeps_it_once() {
        let s = scene(ASKED, "/tmp/acme", None, "");
        ok(tell(&s.home, &[&s.shop]));
        ok(tell(&s.home, &[&s.shop, s.tmp.path()]));
        assert_eq!(ok(Told::read(&s.home)).folders.len(), 2);
    }

    /// Whether the prompt that shows `lines` for its path is for `folder`.
    fn asks_for(lines: &str, folder: &Path) -> bool {
        let screen = ASKED.replace(" /tmp/acme", lines);
        let asked = crate::screen::trust_asked(&screen).unwrap_or_else(|| unreachable!("{screen}"));
        is_for(&asked, folder)
    }

    #[test]
    fn a_path_that_differs_by_a_space_is_another_folder() {
        let tmp = ok(tempfile::tempdir());
        let dir = ok(fs::canonicalize(tmp.path()));
        let (spaced, joined) = (dir.join("a b"), dir.join("ab"));
        ok(fs::create_dir(&spaced));
        ok(fs::create_dir(&joined));
        for (shown, other) in [(&spaced, &joined), (&joined, &spaced)] {
            let line = format!(" │ {}", shown.display());
            assert!(asks_for(&line, shown), "{line}");
            assert!(!asks_for(&line, other), "{line}");
        }
        // Broken right there, it may be either: neither is accepted.
        let broken = format!(" │ {}/a\n │ b", dir.display());
        assert!(!asks_for(&broken, &spaced) && !asks_for(&broken, &joined));
        ok(fs::remove_dir(&joined));
        assert!(asks_for(&broken, &spaced), "only one exists");
    }

    #[test]
    fn a_long_path_wrapped_anywhere_is_read_whole() {
        let tmp = ok(tempfile::tempdir());
        let dir = ok(fs::canonicalize(tmp.path()));
        let long = dir.join("clients of mine/acme/storefront-with-a-long-name");
        ok(fs::create_dir_all(&long));
        let path: Vec<char> = long.display().to_string().chars().collect();
        for width in [40, 41, 42, 43, 44, 45, 46, 47, 48] {
            let lines: Vec<String> = path
                .chunks(width)
                .map(|c| format!(" │ {}", c.iter().collect::<String>().trim()))
                .collect();
            let lines = lines.join("\n");
            assert!(asks_for(&lines, &long), "{lines}");
            assert!(!asks_for(&lines, &dir), "{lines}");
        }
        // Through a link, it is still the same folder.
        let link = dir.join("link");
        ok(std::os::unix::fs::symlink(&long, &link));
        assert!(asks_for(&format!(" {}", link.display()), &long));
    }
}
