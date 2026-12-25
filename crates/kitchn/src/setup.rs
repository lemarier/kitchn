//! `kitchn setup` and `kitchn config`: settings, a check of the tools kitchn
//! needs, the standards, kitchn's skill for the agents, and its palette in Rex.

use std::fmt::Write as _;
use std::fs;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use kitchn_core::{Agent, Config, Home, Post, ProjectConfig, install_standards};

use crate::repo::on_path;
use crate::skill::{self, Snapshot};

/// Marks the block `kitchn setup` manages in Rex's init.lua.
const BEGIN: &str = "-- >>> kitchn (managed by kitchn setup; edit outside this block)";
const END: &str = "-- <<< kitchn";

/// Asks on the terminal; an empty answer keeps `default`.
fn ask(
    input: &mut impl BufRead,
    out: &mut impl Write,
    question: &str,
    default: &str,
) -> Result<String> {
    write!(out, "{question} [{default}]: ")?;
    out.flush()?;
    let mut line = String::new();
    input.read_line(&mut line)?;
    let answer = line.trim();
    Ok(if answer.is_empty() {
        default.to_owned()
    } else {
        answer.to_owned()
    })
}

/// A yes-or-no question whose default is no: only `y` or `yes` is a yes.
fn yes(input: &mut impl BufRead, out: &mut impl Write, question: &str) -> Result<bool> {
    let answer = ask(input, out, question, "y/N")?;
    Ok(matches!(
        answer.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

/// The settings, asked one by one with the current values as defaults.
fn ask_settings(
    input: &mut impl BufRead,
    out: &mut impl Write,
    current: &Config,
) -> Result<Config> {
    let mut c = current.clone();
    c.owner = ask(
        input,
        out,
        "Your name, as agents address you",
        &current.owner,
    )?;
    let fresh = Config::for_name(&c.owner);
    let prefix_default = if c.owner == current.owner {
        current.branch_prefix.clone()
    } else {
        fresh.branch_prefix
    };
    c.branch_prefix = ask(input, out, "Branch prefix for new work", &prefix_default)?;
    let agent = ask(
        input,
        out,
        "Cooks' agent (claude or codex)",
        current.cook_agent().as_str(),
    )?;
    let agent = agent.parse::<Agent>().map_err(|e| anyhow::anyhow!("{e}"))?;
    if agent != current.cook_agent() {
        c.stations.cook.agent = Some(agent);
    }
    let gb = ask(
        input,
        out,
        "Warn below this many GB free",
        &current.min_free_gb.to_string(),
    )?;
    c.min_free_gb = gb.parse().context("a whole number of GB")?;
    Ok(c)
}

/// A tool kitchn uses, and whether it was found.
#[derive(Debug, Clone)]
pub struct Tool {
    /// Its name.
    pub name: &'static str,
    /// Found (and, for gh, logged in).
    pub found: bool,
    /// kitchn cannot work without it.
    pub needed: bool,
    /// What kitchn uses it for.
    pub what: &'static str,
}

impl Tool {
    /// ✓ found, ✗ missing and needed, · missing and optional.
    #[must_use]
    pub const fn mark(&self) -> &'static str {
        match (self.found, self.needed) {
            (true, _) => "✓",
            (false, true) => "✗",
            (false, false) => "·",
        }
    }
}

/// The tools kitchn uses, checked now.
pub fn tool_checks() -> Vec<Tool> {
    let rex = kitchn_core::RexCli::from_env();
    let env = |v: &str| std::env::var_os(v).is_some();
    vec![
        Tool {
            name: "rex",
            found: rex.bin().is_file() || on_path("rex"),
            needed: true,
            what: "runs the agents' tabs",
        },
        Tool {
            name: "git",
            found: on_path("git"),
            needed: true,
            what: "worktrees and branches",
        },
        Tool {
            name: "gh",
            found: on_path("gh"),
            needed: false,
            what: "GitHub issues and PRs, as accounts from kitchn account add github",
        },
        Tool {
            name: "glab",
            found: on_path("glab"),
            needed: false,
            what: "GitLab issues and MRs",
        },
        Tool {
            name: "claude",
            found: on_path("claude") || env("KR_CLAUDE_BIN"),
            needed: true,
            what: "Claude Code",
        },
        Tool {
            name: "codex",
            found: on_path("codex") || env("KR_CODEX_BIN"),
            needed: false,
            what: "Codex: inspections, and posts set to it",
        },
        Tool {
            name: "git-cow",
            found: on_path("git-cow"),
            needed: false,
            what: "fast worktrees",
        },
    ]
}

/// One line per tool; false when a needed one is missing.
fn print_tools(out: &mut impl Write, tools: &[Tool]) -> Result<bool> {
    for t in tools {
        let optional = if !t.found && !t.needed {
            " (optional)"
        } else {
            ""
        };
        writeln!(out, "  {} {:<8} {}{optional}", t.mark(), t.name, t.what)?;
    }
    Ok(tools.iter().all(|t| t.found || !t.needed))
}

/// Rex's init.lua with kitchn's block set to load `palette` (added, or
/// replaced in place); an older hand-written kitchn line is commented out.
pub fn with_palette_block(init: &str, palette: &Path) -> String {
    let block = format!(
        "{BEGIN}\ndofile({:?})\n{END}\n",
        palette.display().to_string()
    );
    if let (Some(a), Some(b)) = (init.find(BEGIN), init.find(END))
        && a < b
    {
        let end = b + END.len();
        let rest = init
            .get(end..)
            .unwrap_or_default()
            .strip_prefix('\n')
            .unwrap_or_else(|| init.get(end..).unwrap_or_default());
        return format!("{}{block}{rest}", init.get(..a).unwrap_or_default());
    }
    let mut text: String = init
        .lines()
        .map(|l| {
            if l.trim_start().starts_with("dofile(") && l.contains("kitchn-rex/rex/kitchn.lua") {
                format!("-- (replaced by kitchn setup) {l}")
            } else {
                l.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    if !text.is_empty() {
        text.push('\n');
    }
    text + &block
}

fn rex_init() -> PathBuf {
    std::env::var_os("HOME")
        .map_or_else(PathBuf::new, PathBuf::from)
        .join(".config/rex/init.lua")
}

/// A backup path next to `init` that does not exist yet: the first backup
/// keeps the owner's original file, later ones get a number. `None` once
/// the numbers run out.
fn backup_path(init: &Path) -> Option<PathBuf> {
    (1..1000u32)
        .map(|n| {
            if n == 1 {
                init.with_extension("lua.before-kitchn")
            } else {
                init.with_extension(format!("lua.before-kitchn.{n}"))
            }
        })
        .find(|p| fs::symlink_metadata(p).is_err())
}

/// The lines `updated` changes in `init`: `-` removed, `+` added, to show
/// before asking.
fn init_change(init: &str, updated: &str) -> Vec<String> {
    let old: Vec<&str> = init.lines().collect();
    let new: Vec<&str> = updated.lines().collect();
    old.iter()
        .filter(|l| !new.contains(l))
        .map(|l| format!("- {l}"))
        .chain(
            new.iter()
                .filter(|l| !old.contains(l) && !l.is_empty())
                .map(|l| format!("+ {l}")),
        )
        .collect()
}

/// Rex's config file: `REX_CONFIG`, else `~/.config/rex/init.lua`.
pub(crate) fn rex_config() -> PathBuf {
    std::env::var_os("REX_CONFIG")
        .filter(|v| !v.is_empty())
        .map_or_else(rex_init, PathBuf::from)
}

/// The directories kitchn's agents run in: its worktrees, and each
/// project's checkout (a sous-chef's, an open task's), sorted, once each.
fn agent_dirs(home: &Home) -> Vec<PathBuf> {
    let mut dirs = vec![home.root().join("worktrees")];
    if let Ok((open, _)) = home.open_tasks() {
        dirs.extend(open.into_iter().map(|m| m.root));
    }
    if let Ok(entries) = fs::read_dir(home.root().join("sous")) {
        dirs.extend(
            entries
                .filter_map(std::result::Result::ok)
                .filter_map(|e| e.file_name().to_str().map(str::to_owned))
                .filter_map(|name| crate::sous::Sous::new(home, &name).meta())
                .map(|m| m.root),
        );
    }
    let mut dirs: Vec<PathBuf> = dirs
        .into_iter()
        .filter(|d| d.is_absolute() && !d.as_os_str().is_empty())
        .collect();
    dirs.sort();
    dirs.dedup();
    dirs
}

/// What `rex config check` says of `file`: `Ok` when kitchn's rules are in
/// force, else why not.
fn check_rules(rex: &Path, file: &Path, agents: &[crate::resume::RuleFor]) -> Result<()> {
    let out = Command::new(rex)
        .args(["config", "check", "--json"])
        .arg(file)
        .output()
        .with_context(|| format!("running {} config check", rex.display()))?;
    let text = String::from_utf8_lossy(&out.stdout);
    if !out.status.success() {
        let start: String = text.trim().chars().take(200).collect();
        bail!(
            "Rex does not take the rules: rex config check failed ({}): {start}; nothing changed",
            out.status
        );
    }
    // The file's own `print` calls come first: the report is the object
    // that starts a line.
    let json = text
        .find("\n{")
        .map_or(text.as_ref(), |at| text.get(at + 1..).unwrap_or_default());
    let json = if text.starts_with('{') {
        text.as_ref()
    } else {
        json
    };
    let v: serde_json::Value = serde_json::from_str(json).with_context(|| {
        let start: String = text.chars().take(200).collect();
        format!("rex config check did not answer with its report: {start}")
    })?;
    let listed = |name: &str| {
        v.get("resume_rules")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|rules| rules.iter().any(|r| r["name"] == name))
    };
    let warnings: Vec<String> = v
        .get("diagnostics")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .map(ToString::to_string)
        .filter(|d| d.contains("kitchn") || d.contains("--settings"))
        .collect();
    let missing: Vec<&str> = agents
        .iter()
        .map(|r| match r.agent {
            Agent::Claude => "kitchn-claude",
            Agent::Codex => "kitchn-codex",
        })
        .filter(|name| !listed(name))
        .collect();
    if v["settings_incomplete"] == true || !missing.is_empty() || !warnings.is_empty() {
        bail!(
            "Rex does not take the rules (missing: {}; {}); nothing changed",
            if missing.is_empty() {
                "none".to_owned()
            } else {
                missing.join(", ")
            },
            if warnings.is_empty() {
                "no warning".to_owned()
            } else {
                warnings.join("; ")
            }
        );
    }
    Ok(())
}

/// `kitchn setup --rex-resume`: prints the trust rules that let Rex bring
/// kitchn's agents back after it restarts, and what they change in Rex's
/// config file; checks them with `rex config check`; asks; and only on yes
/// backs the file up and writes them in (kitchn's block, appended or
/// replaced).
pub fn run_rex_resume() -> Result<()> {
    let bins: Vec<(Agent, String)> = [Agent::Claude, Agent::Codex]
        .into_iter()
        .filter_map(|a| crate::launch::agent_bin(a).ok().map(|b| (a, b)))
        .collect();
    if bins.is_empty() {
        bail!("neither claude nor codex is on PATH (or set KR_CLAUDE_BIN / KR_CODEX_BIN)");
    }
    let stdin = std::io::stdin();
    rex_resume(
        &Home::from_env()?,
        &kitchn_core::RexCli::from_env(),
        &bins,
        &rex_config(),
        (&mut stdin.lock(), &mut std::io::stdout()),
    )
}

/// A new file in `dir` named `prefix` and random letters, created
/// owner-only and never over an existing file or link; removed when dropped.
fn beside(dir: &Path, prefix: &str) -> Result<tempfile::NamedTempFile> {
    tempfile::Builder::new()
        .prefix(prefix)
        .tempfile_in(dir)
        .with_context(|| format!("creating a file in {}", dir.display()))
}

/// Rex's config file at `path`; empty when there is none yet.
fn read_config(path: &Path) -> Result<String> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

/// [`run_rex_resume`] for the agents at `bins`, Rex's config at `path`.
fn rex_resume(
    home: &Home,
    rex: &kitchn_core::RexCli,
    bins: &[(Agent, String)],
    path: &Path,
    (input, out): (&mut impl BufRead, &mut impl Write),
) -> Result<()> {
    let agents: Vec<crate::resume::RuleFor> = bins
        .iter()
        .map(|(agent, bin)| crate::resume::RuleFor {
            agent: *agent,
            bin: bin.clone(),
            fixed: crate::launch::rule_args(*agent),
        })
        .collect();
    let rules = crate::resume::trust_rules(&agents, &agent_dirs(home));
    // A linked init.lua (dotfiles) is changed where it lives; the link stays.
    let linked = fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink());
    let target = if linked {
        fs::canonicalize(path)
            .with_context(|| format!("{} is a link to nothing", path.display()))?
    } else {
        path.to_path_buf()
    };
    if linked {
        writeln!(
            out,
            "{} links to {}: that file is what changes\n",
            path.display(),
            target.display()
        )?;
    }
    let path = target.as_path();
    let old = read_config(path)?;
    let new = crate::resume::with_rules(&old, &rules);
    writeln!(
        out,
        "Trust rules for Rex to resume kitchn's agents:\n\n{rules}"
    )?;
    if new == old {
        writeln!(out, "{} has them already; nothing changed", path.display())?;
        return Ok(());
    }
    write!(out, "{}", crate::resume::diff(path, &old, &new))?;
    // Checked as the file would read, beside it, before anything changes:
    // in a file of this run's own, created new and removed when dropped.
    let dir = path.parent().context("Rex's config file has no folder")?;
    kitchn_core::private::create_dir_all(dir)?;
    let mut draft = beside(dir, "init.lua.kitchn-check.")?;
    draft
        .write_all(new.as_bytes())
        .context("writing the draft")?;
    check_rules(rex.bin(), draft.path(), &agents)?;
    drop(draft);
    if !yes(input, out, &format!("\nAdd them to {}?", path.display()))? {
        writeln!(out, "nothing changed")?;
        return Ok(());
    }
    // What was shown and checked is what gets written: a file changed
    // while the owner decided is left as it is.
    if read_config(path)? != old {
        bail!(
            "{} changed while you decided; nothing changed: run kitchn setup --rex-resume again",
            path.display()
        );
    }
    if !old.is_empty() {
        let backup = backup_path(path).context("no free name to back up init.lua")?;
        kitchn_core::private::write(&backup, &old).context("backing up init.lua")?;
        writeln!(out, "backed up to {}", backup.display())?;
    }
    replace_file(path, &new)?;
    writeln!(
        out,
        "written to {}: run `rex config reload`, then `rex config check` lists kitchn-claude and kitchn-codex",
        path.display()
    )?;
    Ok(())
}

/// Where setup puts kitchn's skill and who reads it: kitchn's skill root,
/// the agents' links and Rex's init.lua, with the binary the Lua scripts
/// call. Read from the environment once ([`Places::from_env`]).
struct Places {
    root: PathBuf,
    targets: Vec<skill::Target>,
    init: PathBuf,
    exe: String,
}

impl Places {
    fn from_env(home: &Home) -> Self {
        Self {
            root: skill::root(home),
            targets: skill::targets(),
            init: rex_init(),
            exe: crate::launch::kitchn_exe(),
        }
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot::for_exe(&self.exe)
    }

    fn palette(&self) -> PathBuf {
        skill::palette_path(&self.root)
    }

    /// Rex's init.lua: empty when there is none. A file that cannot be
    /// read, or is not UTF-8, is an error: kitchn never rewrites what it
    /// could not read.
    fn init_text(&self) -> Result<String> {
        match fs::read(&self.init) {
            Ok(bytes) => String::from_utf8(bytes).map_err(|_| {
                anyhow::anyhow!(
                    "{} is not UTF-8 text; kitchn leaves it alone (add its block by hand)",
                    self.init.display()
                )
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
            Err(e) => Err(e).with_context(|| format!("reading {}", self.init.display())),
        }
    }

    /// The lines loading the palette would change in init.lua.
    fn init_change(&self) -> Result<Vec<String>> {
        let init = self.init_text()?;
        Ok(init_change(
            &init,
            &with_palette_block(&init, &self.palette()),
        ))
    }

    /// The agents that are installed, each with its link.
    fn agents(&self) -> impl Iterator<Item = &skill::Target> {
        self.targets.iter().filter(|t| t.installed)
    }

    /// Whether Rex's init.lua loads the palette from the installed skill.
    fn palette_loaded(&self) -> bool {
        self.init_text()
            .is_ok_and(|init| with_palette_block(&init, &self.palette()) == init)
    }

    /// Whether setup has nothing to do: this binary's snapshot is current,
    /// every installed agent links to it, and Rex loads its palette.
    fn ready(&self) -> bool {
        skill::state(&self.root, &self.snapshot()) == skill::State::Current
            && self
                .agents()
                .all(|t| skill::link_state(&t.link, &self.root) == skill::Link::Ours)
            && self.palette_loaded()
    }

    /// Sets kitchn's block in init.lua to load the installed palette,
    /// backing up the old file. Returns what happened.
    fn load_palette(&self) -> Result<String> {
        let init = self.init_text()?;
        let updated = with_palette_block(&init, &self.palette());
        if updated == init {
            return Ok(format!("already loaded from {}", self.init.display()));
        }
        if let Some(dir) = self.init.parent() {
            fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        let backup = if init.is_empty() {
            None
        } else {
            let path = backup_path(&self.init)
                .with_context(|| format!("too many backups next to {}", self.init.display()))?;
            kitchn_core::private::write(&path, &init)
                .with_context(|| format!("backing up init.lua to {}", path.display()))?;
            Some(path)
        };
        replace_file(&self.init, &updated)?;
        Ok(format!(
            "loaded from {}{} (reload Rex's config to see it)",
            self.init.display(),
            backup.map_or_else(String::new, |b| format!(", old file in {}", b.display()))
        ))
    }

    /// Installs this binary's skill snapshot and, when `connect`, links the
    /// agents' skill folders to it and loads its palette in Rex. One line
    /// per step; a path kitchn did not make is described, never replaced.
    fn install(&self, connect: bool, out: &mut impl Write) -> Result<()> {
        let snap = self.snapshot();
        let done = match skill::install(&self.root, &snap)? {
            skill::Installed::Current => "up to date".to_owned(),
            skill::Installed::Switched { was: None } => "installed".to_owned(),
            skill::Installed::Switched { was: Some(was) } if was == snap.name() => {
                "restored (its files had changed)".to_owned()
            }
            skill::Installed::Switched { was: Some(was) } => format!("updated from {was}"),
        };
        writeln!(
            out,
            "  skill     {} {done} ({})",
            skill::VERSION,
            self.root.join("current").display()
        )?;
        if !connect {
            writeln!(out, "  links     skipped (kitchn setup links them)")?;
            writeln!(out, "  palette   skipped")?;
            return Ok(());
        }
        for t in &self.targets {
            let line = if t.installed {
                match skill::link(&t.link, &self.root) {
                    Ok(skill::Linked::Already) => format!("✓ {}", t.link.display()),
                    Ok(skill::Linked::Made) => format!("✓ {} (linked)", t.link.display()),
                    Ok(skill::Linked::Refused(what)) => {
                        format!("✗ {}", skill::resolve_hint(&t.link, &what))
                    }
                    Err(e) => format!("✗ {e:#}"),
                }
            } else {
                "· not installed".to_owned()
            };
            writeln!(out, "  {:<9} {line}", t.agent.label())?;
        }
        writeln!(out, "  palette   {}", self.load_palette()?)?;
        Ok(())
    }

    /// The skill's state next to this binary's, the links and the palette,
    /// one line each. Changes nothing.
    fn report(&self, out: &mut impl Write) -> Result<()> {
        writeln!(out, "Skill ({}):", skill::NAME)?;
        let installed = match skill::state(&self.root, &self.snapshot()) {
            skill::State::Current => format!("✓ {} installed, as this kitchn", skill::VERSION),
            skill::State::Missing => "✗ not installed: kitchn setup installs it".to_owned(),
            skill::State::Other { version } if version == skill::VERSION => {
                format!("✗ {version} installed from another kitchn build: kitchn setup updates it")
            }
            skill::State::Other { version } => format!(
                "✗ {version} installed, this kitchn is {}: kitchn setup updates it",
                skill::VERSION
            ),
            skill::State::Changed => {
                "✗ its files changed since setup: kitchn setup puts them back".to_owned()
            }
            skill::State::Foreign(what) => format!(
                "✗ {} is {what}, not kitchn's: move it away, then kitchn setup",
                self.root.join("current").display()
            ),
        };
        writeln!(
            out,
            "  {installed} ({})",
            self.root.join("current").display()
        )?;
        for t in &self.targets {
            let line = if t.installed {
                match skill::link_state(&t.link, &self.root) {
                    skill::Link::Ours => format!("✓ {}", t.link.display()),
                    skill::Link::Stale | skill::Link::Missing => {
                        format!("✗ {} not linked: kitchn setup links it", t.link.display())
                    }
                    skill::Link::Foreign(what) => {
                        format!("✗ {}", skill::resolve_hint(&t.link, &what))
                    }
                }
            } else {
                "· not installed".to_owned()
            };
            writeln!(out, "  {:<9} {line}", t.agent.label())?;
        }
        let palette = if let Err(e) = self.init_text() {
            format!("✗ {e:#}")
        } else if self.palette_loaded() {
            format!("✓ loaded from {}", self.init.display())
        } else {
            format!(
                "✗ not loaded from {}: kitchn setup adds it",
                self.init.display()
            )
        };
        writeln!(out, "  palette   {palette}")?;
        Ok(())
    }

    /// The question setup asks before linking the skill and loading the
    /// palette, with the lines it would change in init.lua.
    fn question(&self) -> String {
        let links: Vec<String> = self
            .agents()
            .map(|t| t.link.display().to_string())
            .collect();
        let mut q = format!(
            "Link kitchn's skill for your agents ({}) and load its palette in Rex?",
            links.join(", ")
        );
        let change = match self.init_change() {
            Ok(change) => change,
            Err(e) => vec![format!("{e:#}")],
        };
        if !change.is_empty() {
            let _ = write!(
                q,
                "\n{} would change (the old file is backed up):\n  {}\n",
                self.init.display(),
                change.join("\n  ")
            );
        }
        q
    }
}

/// Replaces `path`'s contents with `text` through a temporary file in the
/// same folder and a rename, so a failed write leaves the old file whole. A
/// linked file (init.lua kept in dotfiles) is replaced where it points; the
/// link stays.
fn replace_file(path: &Path, text: &str) -> Result<()> {
    let real = if fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        fs::canonicalize(path).with_context(|| format!("following {}", path.display()))?
    } else {
        path.to_path_buf()
    };
    let dir = real.parent().unwrap_or_else(|| Path::new("."));
    let mut tmp = tempfile::Builder::new()
        .prefix(".kitchn-")
        .tempfile_in(dir)
        .with_context(|| format!("writing next to {}", real.display()))?;
    tmp.write_all(text.as_bytes())
        .and_then(|()| tmp.as_file().sync_all())
        .with_context(|| format!("writing next to {}", real.display()))?;
    if let Ok(meta) = fs::metadata(&real) {
        fs::set_permissions(tmp.path(), meta.permissions())
            .with_context(|| format!("keeping {}'s mode", real.display()))?;
    }
    tmp.persist(&real)
        .map_err(|e| e.error)
        .with_context(|| format!("replacing {}", real.display()))?;
    Ok(())
}

/// `kitchn setup --check`: the tools and the skill. Changes nothing.
fn check(places: &Places, out: &mut impl Write) -> Result<()> {
    writeln!(out, "Tools:")?;
    let tools_ok = print_tools(out, &tool_checks())?;
    writeln!(out)?;
    places.report(out)?;
    if !tools_ok {
        bail!("a required tool is missing (✗ above)");
    }
    Ok(())
}

/// `kitchn setup --check`: the tools and the skill. Changes nothing.
pub fn run_check() -> Result<()> {
    let home = Home::from_env()?;
    check(&Places::from_env(&home), &mut std::io::stdout())
}

/// `kitchn setup`: a form on a terminal, questions otherwise; `--yes` keeps
/// the current settings, links the skill and loads the palette.
pub fn run_setup(assume_yes: bool, project: Option<&str>) -> Result<()> {
    use std::io::IsTerminal;
    let home = Home::from_env()?;
    let places = Places::from_env(&home);
    let current = Config::read(&home).with_context(|| {
        format!(
            "{} is broken; fix it (kitchn config edit) before setup",
            Config::path(&home).display()
        )
    })?;
    if let Some(p) = project {
        return setup_project(&home, current, p);
    }
    let tools = tool_checks();
    let ready = places.ready();
    let (config, connect) = if assume_yes {
        (current, true)
    } else if std::io::stdin().is_terminal() && std::io::stdout().is_terminal() {
        let form = crate::setup_tui::Form::new(
            &current,
            &tools,
            home.root(),
            ready,
            &crate::account::accounts(&home)?,
            None,
        )
        .palette_change(places.init_change()?);
        let Some(done) = crate::setup_tui::run(form, &current)? else {
            println!("setup cancelled; nothing changed");
            return Ok(());
        };
        done
    } else {
        let stdin = std::io::stdin();
        let mut input = stdin.lock();
        let mut out = std::io::stdout();
        let c = ask_settings(&mut input, &mut out, &current)?;
        let connect = ready || yes(&mut input, &mut out, &places.question())?;
        (c, connect)
    };
    // The settings are chosen: the rest is done whoever reads about it.
    crate::pipe::outlive_reader();
    let mut out = crate::pipe::Out;
    writeln!(out, "kitchn setup · {}", home.root().display())?;
    let path = config.save(&home)?;
    writeln!(out, "  settings  {} (kitchn config edit)", path.display())?;
    let standards = install_standards(home.root())?;
    writeln!(out, "  standards {}", standards.display())?;
    places.install(connect || ready, &mut out)?;
    writeln!(out, "\nTools:")?;
    if !print_tools(&mut out, &tools)? {
        bail!("a required tool is missing (✗ above)");
    }
    writeln!(
        out,
        "\nReady. Per project (a GitHub account, a prefix, stations): kitchn setup <project>"
    )?;
    Ok(())
}

/// `project`'s overrides after a form chose `chosen`: its account and prefix
/// where they differ from `global`, its review guide and stations as the
/// form set them (else what differs from the global stations), and the rest
/// (skills) as stored.
fn overrides(global: &Config, project: &str, chosen: &Config) -> ProjectConfig {
    let mut p = global.projects.get(project).cloned().unwrap_or_default();
    let account = chosen
        .gh_user
        .clone()
        .filter(|_| chosen.gh_user != global.gh_user);
    // Another account: who its commits are by is inferred again.
    if account != p.gh_user {
        p.commit = None;
    }
    p.gh_user = account;
    p.branch_prefix = Some(chosen.branch_prefix.clone()).filter(|b| *b != global.branch_prefix);
    p.review_guide = chosen
        .projects
        .get(project)
        .and_then(|c| c.review_guide.clone());
    p.stations = chosen.projects.get(project).map_or_else(
        || chosen.stations.beyond(&global.stations),
        |c| c.stations.clone(),
    );
    p
}

/// Saves what a setup form chose: the global settings, or `project`'s
/// overrides (only what differs from the global ones). Says what changed.
pub fn save_choice(
    home: &Home,
    global: &mut Config,
    project: Option<&str>,
    chosen: Config,
) -> Result<String> {
    let Some(project) = project else {
        let path = chosen.save(home)?;
        *global = chosen;
        crate::sous::name_accounts(home)?;
        return Ok(format!("saved {}", path.display()));
    };
    let p = overrides(global, project, &chosen);
    if p == ProjectConfig::default() {
        global.projects.remove(project);
    } else {
        global.projects.insert(project.to_owned(), p);
    }
    let path = global.save(home)?;
    let eff = global.for_project(project);
    let mut said = format!(
        "{project}: GitHub {} · branches {}… · cooks with {} (saved in {})",
        eff.gh_user.as_deref().unwrap_or("(no account named)"),
        eff.branch_prefix,
        eff.cook_agent(),
        path.display()
    );
    let settled = crate::identity::settle_project(home, project);
    crate::sous::name_account(home, project)?;
    if let Some(line) = settled {
        said.push_str(" · ");
        said.push_str(&line);
    }
    if eff.gh_user.is_some() {
        said.push_str("; new tabs use it, open ones keep theirs");
    }
    Ok(said)
}

/// `kitchn setup <project>`: that project's account, prefix and stations.
fn setup_project(home: &Home, mut global: Config, project: &str) -> Result<()> {
    use std::io::IsTerminal;
    if !(std::io::stdin().is_terminal() && std::io::stdout().is_terminal()) {
        bail!(
            "kitchn setup {project} needs a terminal; or edit \"projects\" with kitchn config edit"
        );
    }
    let merged = global.for_project(project);
    let form = crate::setup_tui::Form::new(
        &merged,
        &[],
        home.root(),
        true,
        &crate::account::accounts(home)?,
        Some(project),
    )
    .under(&global.stations);
    let Some((chosen, _)) = crate::setup_tui::run(form, &merged)? else {
        println!("setup cancelled; nothing changed");
        return Ok(());
    };
    println!("{}", save_choice(home, &mut global, Some(project), chosen)?);
    Ok(())
}

/// The editor for the settings: `$VISUAL`, `$EDITOR`, VS Code, else the
/// system's text editor.
fn editor() -> Vec<String> {
    for var in ["VISUAL", "EDITOR"] {
        if let Ok(e) = std::env::var(var)
            && !e.trim().is_empty()
        {
            return e.split_whitespace().map(str::to_owned).collect();
        }
    }
    if on_path("code") {
        return vec!["code".into(), "--wait".into()];
    }
    vec!["open".into(), "-t".into(), "-W".into()]
}

/// Who works each post, as comment lines under `kitchn config`: the global
/// stations (marking kitchn's defaults), then each project's overrides.
fn stations_summary(c: &Config) -> Vec<String> {
    let mut lines = vec!["# stations (agent · model):".to_owned()];
    for post in Post::ALL {
        let (agent, _) = c.station(post);
        let model = match c.stations.get(post).model.as_deref() {
            Some(kitchn_core::AGENT_DEFAULT) => "the agent's default model".to_owned(),
            Some(m) if m != kitchn_core::KITCHN_DEFAULT => m.to_owned(),
            Some(_) | None => format!(
                "{} (default)",
                crate::model_picker::kitchn_default_shown(post, agent)
            ),
        };
        let agent = match (agent, c.stations.get(post).agent) {
            (None, _) => format!("the {} agent", post.unset_agent()),
            (Some(a), None) => format!("{a} (default)"),
            (Some(a), Some(_)) => a.to_string(),
        };
        lines.push(format!(
            "#   {:<10} {agent} · {model}",
            post.label().to_lowercase()
        ));
    }
    for (name, p) in &c.projects {
        let own: Vec<String> = Post::ALL
            .iter()
            .filter_map(|post| {
                let s = p.stations.get(*post);
                let set: Vec<&str> = s
                    .agent
                    .map(Agent::as_str)
                    .into_iter()
                    .chain(s.model.as_deref())
                    .collect();
                (!set.is_empty())
                    .then(|| format!("{} {}", post.label().to_lowercase(), set.join(" · ")))
            })
            .collect();
        if !own.is_empty() {
            lines.push(format!("# {name} overrides: {}", own.join("; ")));
        }
    }
    lines
}

/// `kitchn config [edit]`.
pub fn run_config(edit: bool) -> Result<()> {
    let home = Home::from_env()?;
    let path = Config::path(&home);
    if !path.is_file() {
        Config::read(&home)
            .unwrap_or_else(|_| Config::from_git())
            .save(&home)?;
    }
    if !edit {
        println!("{}", fs::read_to_string(&path)?.trim_end());
        println!("# {}", path.display());
        // An invalid file is shown above, then refused, as any command would.
        let config = Config::read(&home)
            .with_context(|| format!("{} is not valid (kitchn config edit)", path.display()))?;
        for line in stations_summary(&config) {
            println!("{line}");
        }
        return Ok(());
    }
    let cmd = editor();
    let (program, args) = cmd.split_first().context("no editor")?;
    let status = Command::new(program)
        .args(args)
        .arg(&path)
        .status()
        .with_context(|| format!("starting {program}"))?;
    if !status.success() {
        bail!("{program} exited with {status}");
    }
    Config::load(&home).with_context(|| {
        format!(
            "{} is not valid now; run kitchn config edit again",
            path.display()
        )
    })?;
    // Named before anything is printed: nobody may read that.
    let named = crate::sous::name_accounts(&home);
    println!("saved {}", path.display());
    named
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `rex` whose `config check` reports `rules` in force.
    fn checking_rex(dir: &Path, rules: &str) -> kitchn_core::RexCli {
        let report =
            format!(r#"{{"settings_incomplete":false,"resume_rules":[{rules}],"diagnostics":[]}}"#);
        crate::test_rex::script(
            dir,
            &format!(
                "  'config check --json '*) echo 'printed by init.lua'; echo '{report}'; exit 0 ;;"
            ),
        )
    }

    fn agents() -> Vec<(Agent, String)> {
        vec![
            (Agent::Claude, "/u/bin/claude".into()),
            (Agent::Codex, "/u/bin/codex".into()),
        ]
    }

    fn resume_setup(
        home: &Home,
        rex: &kitchn_core::RexCli,
        path: &Path,
        answer: &str,
    ) -> (Result<()>, String) {
        let mut out = Vec::new();
        let r = rex_resume(
            home,
            rex,
            &agents(),
            path,
            (&mut answer.as_bytes(), &mut out),
        );
        (r, String::from_utf8_lossy(&out).into_owned())
    }

    #[test]
    fn only_y_or_yes_is_a_yes() {
        for (answer, said) in [
            ("y\n", true),
            ("YES\n", true),
            ("\n", false),
            ("", false),
            ("n\n", false),
            ("yep\n", false),
            ("y/N\n", false),
        ] {
            let mut out = Vec::new();
            let got = yes(&mut answer.as_bytes(), &mut out, "Go?").ok();
            assert_eq!(got, Some(said), "{answer:?}");
        }
    }

    const BOTH: &str = r#"{"name":"kitchn-claude"},{"name":"kitchn-codex"}"#;

    #[test]
    fn rex_resume_shows_the_rules_and_changes_nothing_without_a_yes() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("kr"));
        let init = tmp.path().join("init.lua");
        fs::write(&init, "-- mine\n").unwrap_or_else(|e| unreachable!("{e}"));
        let rex = checking_rex(tmp.path(), BOTH);
        let (r, out) = resume_setup(&home, &rex, &init, "\n");
        assert!(r.is_ok(), "{r:?}");
        assert!(
            out.contains("rex.set(\"resume.trust.kitchn-claude\", {"),
            "{out}"
        );
        assert!(out.contains("+++ "), "a diff: {out}");
        assert!(out.ends_with("nothing changed\n"), "{out}");
        assert_eq!(fs::read_to_string(&init).unwrap_or_default(), "-- mine\n");
        let left: Vec<String> = fs::read_dir(tmp.path())
            .into_iter()
            .flatten()
            .filter_map(std::result::Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("init.lua."))
            .collect();
        assert!(left.is_empty(), "no backup and no draft left: {left:?}");
    }

    #[test]
    fn rex_resume_backs_up_and_appends_on_yes_then_has_nothing_to_do() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("kr"));
        let init = tmp.path().join("init.lua");
        fs::write(&init, "-- mine\n").unwrap_or_else(|e| unreachable!("{e}"));
        let rex = checking_rex(tmp.path(), BOTH);
        let (r, out) = resume_setup(&home, &rex, &init, "y\n");
        assert!(r.is_ok(), "{r:?}");
        let written = fs::read_to_string(&init).unwrap_or_default();
        assert!(
            written.starts_with("-- mine\n\n-- kitchn: resume rules (begin)\n"),
            "{written}"
        );
        assert!(
            written.contains(
                r#"command = { "/u/bin/codex", "resume", rex.match.uuid, "--dangerously-bypass-hook-trust", "-c", "hooks.SessionStart="#
            ),
            "kitchn's hooks pinned in the rule: {written}"
        );
        assert_eq!(
            fs::read_to_string(tmp.path().join("init.lua.before-kitchn"))
                .ok()
                .as_deref(),
            Some("-- mine\n"),
            "{out}"
        );
        // The rules were checked on a draft beside it, never on init.lua.
        let calls = crate::test_rex::calls(tmp.path());
        assert!(calls.contains("init.lua.kitchn-check"), "{calls}");
        let (r, out) = resume_setup(&home, &rex, &init, "y\n");
        assert!(
            r.is_ok() && out.ends_with("has them already; nothing changed\n"),
            "{out}"
        );
    }

    #[test]
    fn rex_resume_has_a_codex_keep_its_subagent_cap() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("kr"));
        let init = tmp.path().join("init.lua");
        let rex = checking_rex(tmp.path(), BOTH);
        let (r, out) = resume_setup(&home, &rex, &init, "y\n");
        assert!(r.is_ok(), "{r:?} {out}");
        let written = fs::read_to_string(&init).unwrap_or_default();
        // Rex resumes with the rule's command: a `-c` outside it is dropped.
        let command = |bin: &str| {
            written
                .lines()
                .find(|l| l.starts_with(&format!("  command = {{ \"{bin}\"")))
                .unwrap_or_default()
        };
        let codex = command("/u/bin/codex");
        for cap in ["1", "3", "16"] {
            assert!(
                codex.contains(&format!(
                    "\"agents.max_concurrent_threads_per_session={cap}\""
                )),
                "{cap}: {codex}"
            );
        }
        for no_cap in ["0", "17"] {
            assert!(
                !codex.contains(&format!("per_session={no_cap}\"")),
                "{no_cap}: {codex}"
            );
        }
        // Claude's cap is in its environment.
        assert!(!command("/u/bin/claude").contains("max_concurrent"));
    }

    /// An answer that, as it is read, has `path` changed by someone else.
    struct EditedMeanwhile<'a> {
        path: &'a Path,
        answer: &'a [u8],
    }

    impl std::io::Read for EditedMeanwhile<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let mut answer = self.answer;
            let n = answer.read(buf)?;
            if n > 0 {
                fs::write(self.path, "-- edited meanwhile\n")?;
            }
            self.answer = answer;
            Ok(n)
        }
    }

    #[test]
    fn rex_resume_leaves_a_file_changed_while_the_owner_decided() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("kr"));
        let init = tmp.path().join("init.lua");
        fs::write(&init, "-- mine\n").unwrap_or_else(|e| unreachable!("{e}"));
        let rex = checking_rex(tmp.path(), BOTH);
        let mut input = std::io::BufReader::new(EditedMeanwhile {
            path: &init,
            answer: b"y\n",
        });
        let mut out = Vec::new();
        let r = rex_resume(&home, &rex, &agents(), &init, (&mut input, &mut out));
        let message = r.map_or_else(|e| format!("{e:#}"), |()| String::new());
        assert!(message.contains("changed while you decided"), "{message}");
        assert_eq!(
            fs::read_to_string(&init).unwrap_or_default(),
            "-- edited meanwhile\n"
        );
    }

    /// An answer that, as it is read, makes `dir` read-only.
    struct LockedMeanwhile<'a> {
        dir: &'a Path,
        answer: &'a [u8],
    }

    impl std::io::Read for LockedMeanwhile<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            use std::os::unix::fs::PermissionsExt;
            let mut answer = self.answer;
            let n = answer.read(buf)?;
            if n > 0 {
                fs::set_permissions(self.dir, fs::Permissions::from_mode(0o500))?;
            }
            self.answer = answer;
            Ok(n)
        }
    }

    #[test]
    fn rex_resume_keeps_the_file_whole_when_writing_fails() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("kr"));
        let conf = tmp.path().join("conf");
        fs::create_dir(&conf).unwrap_or_else(|e| unreachable!("{e}"));
        let init = conf.join("init.lua");
        fs::write(&init, "-- mine\n").unwrap_or_else(|e| unreachable!("{e}"));
        let rex = checking_rex(tmp.path(), BOTH);
        // Nothing can be written beside it once the owner said yes.
        let mut input = std::io::BufReader::new(LockedMeanwhile {
            dir: &conf,
            answer: b"y\n",
        });
        let mut out = Vec::new();
        let r = rex_resume(&home, &rex, &agents(), &init, (&mut input, &mut out));
        let _ = fs::set_permissions(&conf, fs::Permissions::from_mode(0o700));
        assert!(r.is_err(), "a failed write is an error");
        assert_eq!(fs::read_to_string(&init).unwrap_or_default(), "-- mine\n");
    }

    #[test]
    fn rex_resume_never_touches_a_file_already_at_a_drafts_name() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("kr"));
        let init = tmp.path().join("init.lua");
        fs::write(&init, "-- mine\n").unwrap_or_else(|e| unreachable!("{e}"));
        let theirs = tmp.path().join("init.lua.kitchn-check");
        fs::write(&theirs, "keep me").unwrap_or_else(|e| unreachable!("{e}"));
        let rex = checking_rex(tmp.path(), BOTH);
        for answer in ["n\n", "y\n"] {
            let (r, _) = resume_setup(&home, &rex, &init, answer);
            assert!(r.is_ok(), "{r:?}");
            assert_eq!(fs::read_to_string(&theirs).ok().as_deref(), Some("keep me"));
        }
        let left: Vec<String> = fs::read_dir(tmp.path())
            .into_iter()
            .flatten()
            .filter_map(std::result::Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("init.lua.kitchn-"))
            .collect();
        assert_eq!(left, ["init.lua.kitchn-check"], "only theirs is left");
    }

    #[test]
    fn rex_resume_changes_a_linked_init_lua_where_it_lives() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("kr"));
        let dots = tmp.path().join("dotfiles");
        fs::create_dir(&dots).unwrap_or_else(|e| unreachable!("{e}"));
        let real = dots.join("init.lua");
        fs::write(&real, "-- mine\n").unwrap_or_else(|e| unreachable!("{e}"));
        let link = tmp.path().join("init.lua");
        std::os::unix::fs::symlink(&real, &link).unwrap_or_else(|e| unreachable!("{e}"));
        let rex = checking_rex(tmp.path(), BOTH);
        let (r, out) = resume_setup(&home, &rex, &link, "y\n");
        assert!(r.is_ok(), "{r:?}");
        assert!(out.contains("that file is what changes"), "{out}");
        assert!(
            fs::symlink_metadata(&link).is_ok_and(|m| m.file_type().is_symlink()),
            "the link stays a link"
        );
        let written = fs::read_to_string(&real).unwrap_or_default();
        assert!(written.contains(crate::resume::BEGIN), "{written}");
        // A link to nothing is refused, and nothing is made.
        let dangling = tmp.path().join("gone.lua");
        std::os::unix::fs::symlink(tmp.path().join("nowhere.lua"), &dangling)
            .unwrap_or_else(|e| unreachable!("{e}"));
        let (r, _) = resume_setup(&home, &rex, &dangling, "y\n");
        assert!(r.is_err());
        assert!(!tmp.path().join("nowhere.lua").exists());
    }

    #[test]
    fn rex_resume_refuses_a_check_that_failed_even_with_a_report() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("kr"));
        let init = tmp.path().join("init.lua");
        let report = format!(
            r#"{{"settings_incomplete":false,"resume_rules":[{BOTH}],"diagnostics":[{{"message":"bad key"}}]}}"#
        );
        let rex = crate::test_rex::script(
            tmp.path(),
            &format!("  'config check --json '*) echo '{report}'; exit 1 ;;"),
        );
        let (r, _) = resume_setup(&home, &rex, &init, "y\n");
        let message = r.map_or_else(|e| format!("{e:#}"), |()| String::new());
        assert!(message.contains("rex config check failed"), "{message}");
        assert!(!init.exists(), "nothing written");
    }

    #[test]
    fn rex_resume_refuses_rules_rex_does_not_take() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("kr"));
        let init = tmp.path().join("init.lua");
        let one = tmp.path().join("one");
        let junk = tmp.path().join("junk");
        for d in [&one, &junk] {
            fs::create_dir_all(d).unwrap_or_else(|e| unreachable!("{e}"));
        }
        for (rex, why) in [
            (
                checking_rex(&one, r#"{"name":"kitchn-claude"}"#),
                "kitchn-codex",
            ),
            (
                crate::test_rex::script(&junk, "  *) echo 'not json'; exit 0 ;;"),
                "report",
            ),
        ] {
            let (r, _) = resume_setup(&home, &rex, &init, "y\n");
            let message = r.map_or_else(|e| format!("{e:#}"), |()| String::new());
            assert!(message.contains(why), "{message}");
            assert!(!init.exists(), "nothing written");
            assert!(!tmp.path().join("init.lua.kitchn-check").exists());
        }
    }

    #[test]
    fn overrides_keep_only_what_differs() {
        let global = Config::for_name("Dana");
        let mut chosen = global.clone();
        assert_eq!(overrides(&global, "eu", &chosen), ProjectConfig::default());
        chosen.gh_user = Some("work".into());
        chosen.stations.cook.agent = Some(Agent::Codex);
        let p = overrides(&global, "eu", &chosen);
        assert_eq!(
            (p.gh_user.as_deref(), p.branch_prefix, p.stations.cook.agent),
            (Some("work"), None, Some(Agent::Codex))
        );
    }

    #[test]
    fn config_lists_stations_and_project_overrides() {
        let mut c = Config::for_name("Dana");
        c.stations.sous_chef.agent = Some(Agent::Codex);
        c.stations.cook.model = Some("claude-fable-5-2".into());
        let mut eu = ProjectConfig::default();
        eu.stations.cook.agent = Some(Agent::Codex);
        eu.stations.cook.model = Some("luna".into());
        eu.stations.gardener.model = Some("sol".into());
        c.projects.insert("eu".into(), eu);
        c.projects.insert("bare".into(), ProjectConfig::default());
        let lines = stations_summary(&c);
        assert_eq!(
            lines.get(..4).map(<[String]>::to_vec),
            Some(vec![
                "# stations (agent · model):".to_owned(),
                "#   sous-chef  codex · gpt-6-sol (default)".to_owned(),
                "#   cook       claude (default) · claude-fable-5-2".to_owned(),
                "#   inspector  the other agent · opus or gpt-6-sol (default)".to_owned(),
            ])
        );
        assert_eq!(
            lines.last().map(String::as_str),
            Some("# eu overrides: cook codex · luna; gardener sol")
        );
        assert!(!lines.iter().any(|l| l.contains("bare")), "{lines:?}");
        assert_eq!(stations_summary(&Config::default()).len(), 9);
        assert!(
            stations_summary(&Config::default())
                .contains(&"#   pass       claude (default) · sonnet (default)".to_owned())
        );
        assert_eq!(
            stations_summary(&Config::default())
                .last()
                .map(String::as_str),
            Some("#   quick      the cook's agent · sonnet or gpt-6-luna (default)")
        );
    }

    #[test]
    fn palette_block_is_added_once_and_replaced_in_place() {
        let p = Path::new("/h/.kitchn-rex/rex/kitchn.lua");
        let first = with_palette_block("rex.theme = 'x'\n", p);
        assert!(first.starts_with("rex.theme = 'x'\n\n-- >>> kitchn"));
        assert_eq!(
            with_palette_block(&first, p),
            first,
            "running setup twice changes nothing"
        );
        let moved = with_palette_block(&first, Path::new("/other/kitchn.lua"));
        assert_eq!(moved.matches(BEGIN).count(), 1);
        assert!(moved.contains("/other/kitchn.lua") && !moved.contains("/h/.kitchn-rex"));
    }

    #[test]
    fn old_hand_written_line_is_commented_out() {
        let init = "-- kitchn-rex: palette\ndofile(os.getenv(\"HOME\") .. \"/.claude/skills/kitchn-rex/rex/kitchn.lua\")\n";
        let out = with_palette_block(init, Path::new("/k.lua"));
        assert!(out.contains("-- (replaced by kitchn setup) dofile("));
        assert!(out.ends_with("dofile(\"/k.lua\")\n-- <<< kitchn\n"));
    }

    /// Places under a scratch folder: kitchn's home, Claude's and Codex's
    /// skill folders, and Rex's init.lua.
    fn scratch(dir: &Path, codex: bool) -> Places {
        Places {
            root: dir.join(".kitchn-rex/skill"),
            targets: vec![
                skill::Target {
                    agent: skill::Agent::Claude,
                    link: dir.join(".claude/skills").join(skill::NAME),
                    installed: true,
                },
                skill::Target {
                    agent: skill::Agent::Codex,
                    link: dir.join(".codex/skills").join(skill::NAME),
                    installed: codex,
                },
            ],
            init: dir.join(".config/rex/init.lua"),
            exe: dir.join(".local/bin/kitchn").display().to_string(),
        }
    }

    fn run_install(p: &Places, connect: bool) -> String {
        let mut out = Vec::new();
        p.install(connect, &mut out)
            .unwrap_or_else(|e| unreachable!("{e:#}"));
        String::from_utf8(out).unwrap_or_else(|e| unreachable!("{e}"))
    }

    fn report(p: &Places) -> String {
        let mut out = Vec::new();
        p.report(&mut out).unwrap_or_else(|e| unreachable!("{e:#}"));
        String::from_utf8(out).unwrap_or_else(|e| unreachable!("{e}"))
    }

    #[test]
    fn a_fresh_setup_installs_links_and_loads_the_skill() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let p = scratch(tmp.path(), true);
        assert!(!p.ready());
        assert!(report(&p).contains("✗ not installed"));
        let said = run_install(&p, true);
        assert!(
            said.contains(&format!("{} installed", skill::VERSION)),
            "{said}"
        );
        assert!(said.contains("(linked)"), "{said}");
        for t in &p.targets {
            let skill_md =
                fs::read_to_string(t.link.join("SKILL.md")).unwrap_or_else(|e| unreachable!("{e}"));
            assert!(skill_md.contains("kitchn"));
        }
        let init = fs::read_to_string(&p.init).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(init.contains(&format!("{:?}", p.palette().display().to_string())));
        assert!(p.palette().is_file(), "init.lua loads a file that exists");
        let lua = fs::read_to_string(p.palette()).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(lua.starts_with(&format!("local KITCHN_SELF = {:?}\n", p.exe)));
        assert!(p.ready());
        assert!(!report(&p).contains('✗'), "{}", report(&p));
        assert!(run_install(&p, true).contains("up to date"));
        let skill_md = p.root.join("current/SKILL.md");
        fs::write(&skill_md, "edited").unwrap_or_else(|e| unreachable!("{e}"));
        assert!(report(&p).contains("files changed since setup"));
        assert!(run_install(&p, true).contains("restored"));
        assert!(p.ready());
    }

    #[test]
    fn without_codex_only_claude_is_linked_and_skipping_links_nothing() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let p = scratch(tmp.path(), false);
        let said = run_install(&p, false);
        assert!(said.contains("links     skipped"), "{said}");
        assert!(fs::symlink_metadata(&p.targets[0].link).is_err());
        assert!(!p.init.exists(), "init.lua is left alone");
        let said = run_install(&p, true);
        assert!(said.contains("Codex     · not installed"), "{said}");
        assert!(fs::symlink_metadata(&p.targets[1].link).is_err());
        assert!(p.ready());
    }

    #[test]
    fn an_upgrade_is_reported_then_switched_and_links_need_no_change() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let mut p = scratch(tmp.path(), true);
        let _ = run_install(&p, true);
        let first = fs::read_link(&p.targets[0].link).ok();
        p.exe = "/new/place/kitchn".into();
        assert!(!p.ready());
        assert!(
            report(&p).contains("installed from another kitchn build: kitchn setup updates it"),
            "{}",
            report(&p)
        );
        let said = run_install(&p, true);
        assert!(said.contains("updated from"), "{said}");
        assert_eq!(fs::read_link(&p.targets[0].link).ok(), first, "same link");
        let lua = fs::read_to_string(p.palette()).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(lua.starts_with("local KITCHN_SELF = \"/new/place/kitchn\"\n"));
        assert!(p.ready());
    }

    #[test]
    fn a_foreign_skill_folder_is_left_alone_and_explained() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let p = scratch(tmp.path(), false);
        let clone = tmp.path().join("src/kitchn/skills/kitchn-rex");
        fs::create_dir_all(&clone).unwrap_or_else(|e| unreachable!("{e}"));
        let link = &p.targets[0].link;
        fs::create_dir_all(link.parent().unwrap_or(link)).unwrap_or_else(|e| unreachable!("{e}"));
        std::os::unix::fs::symlink(&clone, link).unwrap_or_else(|e| unreachable!("{e}"));
        let said = run_install(&p, true);
        assert!(
            said.contains("✗") && said.contains("leaves it alone"),
            "{said}"
        );
        assert_eq!(fs::read_link(link).ok(), Some(clone));
        assert!(!p.ready());
        assert!(report(&p).contains("move it away"));
    }

    #[test]
    fn the_old_init_line_is_migrated_once_with_a_backup() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let p = scratch(tmp.path(), false);
        let old = "rex.theme = 'x'\n-- kitchn-rex: palette\n\
                   dofile(os.getenv(\"HOME\") .. \"/.claude/skills/kitchn-rex/rex/kitchn.lua\")\n";
        fs::create_dir_all(p.init.parent().unwrap_or(&p.init))
            .unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(&p.init, old).unwrap_or_else(|e| unreachable!("{e}"));
        let q = p.question();
        assert!(q.contains("- dofile(os.getenv"), "{q}");
        assert!(q.contains("+ -- (replaced by kitchn setup) dofile("), "{q}");
        assert!(q.contains(&format!(
            "+ dofile({:?})",
            p.palette().display().to_string()
        )));
        let said = run_install(&p, true);
        assert!(said.contains("old file in"), "{said}");
        let backup = p.init.with_extension("lua.before-kitchn");
        assert_eq!(fs::read_to_string(&backup).ok().as_deref(), Some(old));
        let migrated = fs::read_to_string(&p.init).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(migrated.starts_with("rex.theme = 'x'\n"));
        assert_eq!(migrated.matches(BEGIN).count(), 1);
        assert!(
            run_install(&p, true).contains("already loaded"),
            "once only"
        );
        assert!(
            !p.init.with_extension("lua.before-kitchn.2").exists(),
            "no second backup"
        );
    }

    #[test]
    fn a_block_from_an_older_setup_is_pointed_at_the_snapshot() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let p = scratch(tmp.path(), false);
        let older = with_palette_block("", Path::new("/h/.kitchn-rex/rex/kitchn.lua"));
        fs::create_dir_all(p.init.parent().unwrap_or(&p.init))
            .unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(&p.init, &older).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(p.init.with_extension("lua.before-kitchn"), "original")
            .unwrap_or_else(|e| unreachable!("{e}"));
        let _ = run_install(&p, true);
        let now = fs::read_to_string(&p.init).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(!now.contains("/h/.kitchn-rex/rex/") && now.contains("skill/current/rex"));
        assert_eq!(
            fs::read_to_string(p.init.with_extension("lua.before-kitchn"))
                .ok()
                .as_deref(),
            Some("original"),
            "an earlier backup is never overwritten"
        );
        assert_eq!(
            fs::read_to_string(p.init.with_extension("lua.before-kitchn.2"))
                .ok()
                .as_deref(),
            Some(older.as_str())
        );
    }

    #[test]
    fn an_init_lua_kitchn_cannot_read_is_left_whole() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let p = scratch(tmp.path(), false);
        fs::create_dir_all(p.init.parent().unwrap_or(&p.init))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let bytes = b"rex.theme = '\xff'\n".to_vec();
        fs::write(&p.init, &bytes).unwrap_or_else(|e| unreachable!("{e}"));
        let mut out = Vec::new();
        let failed = p.install(true, &mut out);
        assert!(
            failed.is_err_and(|e| format!("{e:#}").contains("not UTF-8")),
            "refused"
        );
        assert_eq!(fs::read(&p.init).ok(), Some(bytes), "untouched");
        assert!(!p.init.with_extension("lua.before-kitchn").exists());
        assert!(report(&p).contains("not UTF-8"));
        assert!(p.question().contains("not UTF-8"));
    }

    #[test]
    fn a_redirected_init_lua_keeps_its_link() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let p = scratch(tmp.path(), false);
        let real = tmp.path().join("dotfiles/init.lua");
        fs::create_dir_all(real.parent().unwrap_or(&real)).unwrap_or_else(|e| unreachable!("{e}"));
        fs::create_dir_all(p.init.parent().unwrap_or(&p.init))
            .unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(&real, "rex.theme = 'x'\n").unwrap_or_else(|e| unreachable!("{e}"));
        std::os::unix::fs::symlink(&real, &p.init).unwrap_or_else(|e| unreachable!("{e}"));
        let _ = run_install(&p, true);
        assert!(
            fs::symlink_metadata(&p.init).is_ok_and(|m| m.file_type().is_symlink()),
            "init.lua is still the owner's link"
        );
        let text = fs::read_to_string(&real).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(text.contains(BEGIN));
    }

    #[test]
    fn empty_init_gets_just_the_block() {
        let out = with_palette_block("", Path::new("/k.lua"));
        assert!(out.starts_with(BEGIN));
    }

    #[test]
    fn settings_questions_keep_defaults_and_follow_a_new_name() {
        let current = Config::for_name("Dana");
        let mut out = Vec::new();
        let kept = ask_settings(&mut "\n\n\n\n".as_bytes(), &mut out, &current)
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(kept, current);
        let changed = ask_settings(&mut "Lee\n\ncodex\n50\n".as_bytes(), &mut out, &current)
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            (
                changed.owner.as_str(),
                changed.branch_prefix.as_str(),
                changed.cook_agent(),
                changed.min_free_gb
            ),
            ("Lee", "lee/", Agent::Codex, 50)
        );
        assert!(ask_settings(&mut "Lee\n\nnobody\n".as_bytes(), &mut out, &current).is_err());
    }
}
