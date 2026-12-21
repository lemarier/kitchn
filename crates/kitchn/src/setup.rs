//! `kitchn setup` and `kitchn config`: settings, a check of the tools kitchn
//! needs, the standards, and kitchn's palette in Rex.

use std::fs;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use kitchn_core::{Agent, Config, Home, Post, ProjectConfig, install_standards};

use crate::repo::on_path;

/// The palette script, built into the binary.
const PALETTE_LUA: &str = include_str!("../../../skills/kitchn-rex/rex/kitchn.lua");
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

fn yes(input: &mut impl BufRead, out: &mut impl Write, question: &str) -> Result<bool> {
    Ok(ask(input, out, question, "y/N")?
        .to_ascii_lowercase()
        .starts_with('y'))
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
    let gh_auth = || {
        Command::new("gh")
            .args(["auth", "status"])
            .output()
            .is_ok_and(|o| o.status.success())
    };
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
            found: on_path("gh") && gh_auth(),
            needed: false,
            what: "GitHub issues and PRs (logged in)",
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

/// Writes the palette script and, when `load`, kitchn's block in Rex's
/// init.lua (backing up the old file). Returns what happened, for the user.
fn install_palette(home: &Home, load: bool) -> Result<String> {
    let palette = write_palette(home, &crate::launch::kitchn_exe())?;
    let init_path = rex_init();
    let init = fs::read_to_string(&init_path).unwrap_or_default();
    let updated = with_palette_block(&init, &palette);
    if updated == init {
        return Ok(format!("already loaded from {}", init_path.display()));
    }
    if !load {
        return Ok("skipped".into());
    }
    if let Some(dir) = init_path.parent() {
        kitchn_core::private::create_dir_all(dir)?;
    }
    if !init.is_empty() {
        kitchn_core::private::write(init_path.with_extension("lua.before-kitchn"), &init)
            .context("backing up init.lua")?;
    }
    kitchn_core::private::write(&init_path, updated)
        .with_context(|| format!("writing {}", init_path.display()))?;
    Ok(format!(
        "added to {} (reload Rex's config to see it)",
        init_path.display()
    ))
}

/// Writes the palette script under `home`, set to call `exe`.
fn write_palette(home: &Home, exe: &str) -> Result<PathBuf> {
    let palette = home.root().join("rex").join("kitchn.lua");
    if let Some(dir) = palette.parent() {
        kitchn_core::private::create_dir_all(dir)?;
    }
    kitchn_core::private::write(&palette, crate::launch::with_kitchn_self(PALETTE_LUA, exe))
        .with_context(|| format!("writing {}", palette.display()))?;
    Ok(palette)
}

/// Whether Rex's init.lua already loads this palette.
fn palette_loaded(home: &Home) -> bool {
    let palette = home.root().join("rex").join("kitchn.lua");
    let init = fs::read_to_string(rex_init()).unwrap_or_default();
    with_palette_block(&init, &palette) == init
}

/// `kitchn setup`: a form on a terminal, questions otherwise; `--yes` keeps
/// the current settings and loads the palette.
pub fn run_setup(assume_yes: bool, project: Option<&str>) -> Result<()> {
    use std::io::IsTerminal;
    let home = Home::from_env()?;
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
    let (config, load_palette) = if assume_yes {
        (current, true)
    } else if std::io::stdin().is_terminal() && std::io::stdout().is_terminal() {
        let form = crate::setup_tui::Form::new(
            &current,
            &tools,
            home.root(),
            palette_loaded(&home),
            &crate::account::accounts(),
            None,
        );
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
        let load = yes(
            &mut input,
            &mut out,
            &format!("Load kitchn's palette in Rex ({})?", rex_init().display()),
        )?;
        (c, load)
    };
    let mut out = std::io::stdout();
    writeln!(out, "kitchn setup · {}", home.root().display())?;
    let path = config.save(&home)?;
    writeln!(out, "  settings  {} (kitchn config edit)", path.display())?;
    let standards = install_standards(home.root())?;
    writeln!(out, "  standards {}", standards.display())?;
    writeln!(out, "  palette   {}", install_palette(&home, load_palette)?)?;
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
/// where they differ from `global`, its stations as the form set them (else
/// what differs from the global ones), and the rest (skills) as stored.
fn overrides(global: &Config, project: &str, chosen: &Config) -> ProjectConfig {
    let mut p = global.projects.get(project).cloned().unwrap_or_default();
    p.gh_user = chosen
        .gh_user
        .clone()
        .filter(|_| chosen.gh_user != global.gh_user);
    p.branch_prefix = Some(chosen.branch_prefix.clone()).filter(|b| *b != global.branch_prefix);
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
        eff.gh_user.as_deref().unwrap_or("(gh's active account)"),
        eff.branch_prefix,
        eff.cook_agent(),
        path.display()
    );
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
        &crate::account::accounts(),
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
            (None, _) => "the other agent".to_owned(),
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
    println!("saved {}", path.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(stations_summary(&Config::default()).len(), 8);
        assert!(
            stations_summary(&Config::default())
                .contains(&"#   pass       claude (default) · sonnet (default)".to_owned())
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

    #[test]
    fn palette_calls_the_binary_that_wrote_it() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("kitchn-rex"));
        let exe = tmp.path().join(".local/bin/kitchn").display().to_string();
        let path = write_palette(&home, &exe).unwrap_or_else(|e| unreachable!("{e}"));
        let written = fs::read_to_string(&path).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(written.starts_with(&format!("local KITCHN_SELF = \"{exe}\"\n")));
        assert!(written.ends_with(PALETTE_LUA));
        assert!(!written.contains(".cargo/bin"));
    }

    #[test]
    fn palette_is_rewritten_for_a_new_binary() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        write_palette(&home, "/old/kitchn").unwrap_or_else(|e| unreachable!("{e}"));
        let path =
            write_palette(&home, "/h/.local/bin/kitchn").unwrap_or_else(|e| unreachable!("{e}"));
        let written = fs::read_to_string(&path).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(written.starts_with("local KITCHN_SELF = \"/h/.local/bin/kitchn\"\n"));
        assert!(!written.contains("/old/kitchn"));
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
