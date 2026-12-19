//! The models Setup's picker offers for each agent: Codex's from its local
//! model cache, Claude's aliases. Everything here only reads; nothing under
//! `~/.codex` or `~/.claude` is ever copied or written.

use std::fmt;
use std::path::{Path, PathBuf};

use kitchn_core::Agent;
use serde::Deserialize;

/// Claude Code's model aliases, in the order the picker lists them.
const CLAUDE_ALIASES: [&str; 4] = ["fable", "opus", "sonnet", "haiku"];

/// A model the picker offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Model {
    /// What kitchn passes as `--model`.
    pub id: String,
    /// What else is known about it: Codex's display name, or the full id a
    /// Claude alias resolves to.
    pub detail: Option<String>,
}

/// Why Codex's model list could not be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CacheProblem {
    /// There is no cache (Codex never ran, or `CODEX_HOME` points elsewhere).
    Missing,
    /// It is there but could not be read.
    Unreadable(String),
    /// It is not the JSON kitchn knows.
    Malformed(String),
    /// It parsed but lists no model kitchn can pass.
    Empty,
}

impl fmt::Display for CacheProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing => f.write_str("no Codex model cache"),
            Self::Unreadable(e) => write!(f, "Codex's model cache is unreadable ({e})"),
            Self::Malformed(e) => write!(f, "Codex's model cache is not as expected ({e})"),
            Self::Empty => f.write_str("Codex's model cache lists no models"),
        }
    }
}

/// Codex's `models_cache.json`, as far as kitchn reads it.
#[derive(Deserialize)]
struct Cache {
    models: Vec<CachedModel>,
}

/// One model in Codex's cache.
#[derive(Deserialize)]
struct CachedModel {
    slug: String,
    #[serde(default)]
    display_name: Option<String>,
    /// `list` or `hide`: Codex's own picker leaves hidden ones out.
    #[serde(default)]
    visibility: Option<String>,
    /// Codex's order, lowest first.
    #[serde(default)]
    priority: Option<i64>,
}

/// Codex's listed models from the text of its `models_cache.json`, in
/// Codex's order; hidden ones and names kitchn could not pass are left out.
///
/// # Errors
/// [`CacheProblem::Malformed`] when it is not the cache's JSON,
/// [`CacheProblem::Empty`] when no model is left.
pub fn parse_codex_cache(text: &str) -> Result<Vec<Model>, CacheProblem> {
    let cache: Cache =
        serde_json::from_str(text).map_err(|e| CacheProblem::Malformed(e.to_string()))?;
    let mut listed: Vec<CachedModel> = cache
        .models
        .into_iter()
        .filter(|m| m.visibility.as_deref() != Some("hide"))
        .filter(|m| kitchn_core::valid_model(&m.slug))
        .collect();
    listed.sort_by_key(|m| m.priority.unwrap_or(i64::MAX));
    if listed.is_empty() {
        return Err(CacheProblem::Empty);
    }
    Ok(listed
        .into_iter()
        .map(|m| Model {
            detail: m
                .display_name
                .filter(|d| !d.trim().is_empty() && *d != m.slug),
            id: m.slug,
        })
        .collect())
}

/// Codex's listed models from `codex_home/models_cache.json`.
///
/// # Errors
/// The [`CacheProblem`] that kept the list from being read.
pub fn read_codex_cache(codex_home: &Path) -> Result<Vec<Model>, CacheProblem> {
    let path = codex_home.join("models_cache.json");
    let text = std::fs::read_to_string(&path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => CacheProblem::Missing,
        _ => CacheProblem::Unreadable(e.kind().to_string()),
    })?;
    parse_codex_cache(&text)
}

/// Claude's aliases, each with the full id it resolves to when Claude Code
/// says so locally: its `ANTHROPIC_DEFAULT_<ALIAS>_MODEL` setting in `env`.
pub fn claude_aliases(env: impl Fn(&str) -> Option<String>) -> Vec<Model> {
    CLAUDE_ALIASES
        .iter()
        .map(|alias| Model {
            id: (*alias).to_owned(),
            detail: env(&format!(
                "ANTHROPIC_DEFAULT_{}_MODEL",
                alias.to_ascii_uppercase()
            ))
            .filter(|m| kitchn_core::valid_model(m)),
        })
        .collect()
}

/// The model `agent` uses when kitchn passes none, as the `model` key of
/// its own settings in `folder` says: Codex's `config.toml`, Claude Code's
/// `settings.json`. Only that key is read; a missing or malformed file, or
/// a value kitchn could not pass, is not known.
fn configured_default(agent: Agent, folder: &Path) -> Option<String> {
    let model = match agent {
        Agent::Codex => {
            let text = std::fs::read_to_string(folder.join("config.toml")).ok()?;
            let table: toml::Table = text.parse().ok()?;
            table.get("model")?.as_str()?.to_owned()
        }
        Agent::Claude => {
            let text = std::fs::read_to_string(folder.join("settings.json")).ok()?;
            let value: serde_json::Value = serde_json::from_str(&text).ok()?;
            value.get("model")?.as_str()?.to_owned()
        }
    };
    kitchn_core::valid_model(&model).then_some(model)
}

/// What the picker offers for each agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Catalog {
    /// Codex's models, or why they are not known.
    pub codex: Result<Vec<Model>, CacheProblem>,
    /// Claude's aliases.
    pub claude: Vec<Model>,
    /// The model Codex uses by default, when known.
    pub codex_default: Option<String>,
    /// The model Claude uses by default, when known.
    pub claude_default: Option<String>,
}

/// Where each agent keeps its files.
#[derive(Debug, Clone, Default)]
pub struct AgentHomes {
    /// Codex's folder: `$CODEX_HOME`, else `~/.codex`.
    pub codex: Option<PathBuf>,
    /// Claude Code's folder: `~/.claude`.
    pub claude: Option<PathBuf>,
}

impl AgentHomes {
    /// The folders under `home`, Codex's moved by `codex_home`
    /// (`CODEX_HOME`) and Claude Code's by `claude_dir`
    /// (`CLAUDE_CONFIG_DIR`) when set.
    #[must_use]
    pub fn under(
        home: Option<&Path>,
        codex_home: Option<PathBuf>,
        claude_dir: Option<PathBuf>,
    ) -> Self {
        Self {
            codex: codex_home.or_else(|| home.map(|h| h.join(".codex"))),
            claude: claude_dir.or_else(|| home.map(|h| h.join(".claude"))),
        }
    }
}

impl Catalog {
    /// The catalog from the agents' folders and `env`; an environment
    /// setting wins over a settings file.
    pub fn read_from(homes: &AgentHomes, env: impl Fn(&str) -> Option<String>) -> Self {
        let codex = homes.codex.as_deref();
        let claude = homes.claude.as_deref();
        Self {
            codex: codex.map_or(Err(CacheProblem::Missing), read_codex_cache),
            claude: claude_aliases(&env),
            codex_default: codex.and_then(|f| configured_default(Agent::Codex, f)),
            claude_default: env("ANTHROPIC_MODEL")
                .filter(|m| kitchn_core::valid_model(m))
                .or_else(|| claude.and_then(|f| configured_default(Agent::Claude, f))),
        }
    }

    /// The catalog of this machine: `$CODEX_HOME`, else `~/.codex`;
    /// `$CLAUDE_CONFIG_DIR`, else `~/.claude`; and the process's
    /// environment.
    pub fn read() -> Self {
        let set = |k: &str| {
            std::env::var_os(k)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        };
        let homes = AgentHomes::under(
            set("HOME").as_deref(),
            set("CODEX_HOME"),
            set("CLAUDE_CONFIG_DIR"),
        );
        Self::read_from(&homes, |k| std::env::var(k).ok())
    }

    /// The models offered for `agent`, or why there are none to offer.
    pub fn models(&self, agent: Agent) -> Result<&[Model], &CacheProblem> {
        match agent {
            Agent::Codex => self.codex.as_deref(),
            Agent::Claude => Ok(&self.claude),
        }
    }

    /// What `agent`'s default is shown as: a Claude alias as the full id it
    /// resolves to, when known.
    pub fn default_shown(&self, agent: Agent) -> Option<String> {
        let d = self.default_of(agent)?;
        let full = match agent {
            Agent::Claude => self
                .claude
                .iter()
                .find(|m| m.id == d)
                .and_then(|m| m.detail.clone()),
            Agent::Codex => None,
        };
        Some(full.unwrap_or_else(|| d.to_owned()))
    }

    /// What `agent` uses when no model is set, when known.
    pub fn default_of(&self, agent: Agent) -> Option<&str> {
        match agent {
            Agent::Codex => self.codex_default.as_deref(),
            Agent::Claude => self.claude_default.as_deref(),
        }
    }
}

/// A Codex cache in the real file's shape, with an invented model list:
/// the demo house's and the tests'.
pub const FIXTURE: &str = include_str!("../tests/fixtures/codex-models-cache.json");

#[cfg(test)]
mod tests {
    use super::*;

    use super::FIXTURE;

    fn ids(models: &[Model]) -> Vec<&str> {
        models.iter().map(|m| m.id.as_str()).collect()
    }

    #[test]
    fn the_cache_lists_codex_models_in_its_order_without_hidden_ones() {
        let models = parse_codex_cache(FIXTURE).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(ids(&models), ["nova-3", "nova-3-mini", "vega-2", "orion-1"]);
        assert_eq!(
            models.first().and_then(|m| m.detail.as_deref()),
            Some("Nova 3")
        );
        assert_eq!(
            models.last().map(|m| m.detail.clone()),
            Some(None),
            "no display name, or one equal to the slug, adds nothing"
        );
    }

    #[test]
    fn a_missing_cache_and_a_malformed_one_say_why() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(read_codex_cache(dir.path()), Err(CacheProblem::Missing));
        std::fs::write(dir.path().join("models_cache.json"), "{\"models\": 3}")
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(matches!(
            read_codex_cache(dir.path()),
            Err(CacheProblem::Malformed(_))
        ));
        std::fs::write(dir.path().join("models_cache.json"), "not json")
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(matches!(
            read_codex_cache(dir.path()),
            Err(CacheProblem::Malformed(_))
        ));
    }

    #[test]
    fn a_cache_with_only_hidden_or_unpassable_models_is_empty() {
        let text = r#"{"models": [
            {"slug": "secret", "visibility": "hide"},
            {"slug": "has space", "visibility": "list"}
        ]}"#;
        assert_eq!(parse_codex_cache(text), Err(CacheProblem::Empty));
    }

    #[test]
    fn reading_the_cache_leaves_codex_home_as_it_was() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let path = dir.path().join("models_cache.json");
        std::fs::write(&path, FIXTURE).unwrap_or_else(|e| unreachable!("{e}"));
        let before = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
        let homes = AgentHomes {
            codex: Some(dir.path().to_owned()),
            claude: None,
        };
        let catalog = Catalog::read_from(&homes, |_| None);
        assert_eq!(catalog.models(Agent::Codex).map(<[Model]>::len), Ok(4));
        let names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap_or_else(|e| unreachable!("{e}"))
            .filter_map(|e| e.ok().map(|e| e.file_name()))
            .collect();
        assert_eq!(names, ["models_cache.json"], "nothing written beside it");
        assert_eq!(
            std::fs::metadata(&path).and_then(|m| m.modified()).ok(),
            before
        );
    }

    #[test]
    fn claude_aliases_resolve_only_when_claude_code_says_so() {
        let bare = claude_aliases(|_| None);
        assert_eq!(ids(&bare), ["fable", "opus", "sonnet", "haiku"]);
        assert!(bare.iter().all(|m| m.detail.is_none()));
        let set = claude_aliases(|k| match k {
            "ANTHROPIC_DEFAULT_OPUS_MODEL" => Some("claude-opus-5-5".into()),
            "ANTHROPIC_DEFAULT_HAIKU_MODEL" => Some("bad model".into()),
            _ => None,
        });
        let detail = |id: &str| {
            set.iter()
                .find(|m| m.id == id)
                .and_then(|m| m.detail.clone())
        };
        assert_eq!(detail("opus").as_deref(), Some("claude-opus-5-5"));
        assert_eq!(detail("haiku"), None, "an unpassable id is not shown");
    }

    /// A scratch HOME with `.codex/config.toml` and `.claude/settings.json`
    /// holding `codex` and `claude` when given.
    fn scratch_home(codex: Option<&str>, claude: Option<&str>) -> tempfile::TempDir {
        let home = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        for (dir, file, text) in [
            (".codex", "config.toml", codex),
            (".claude", "settings.json", claude),
        ] {
            let dir = home.path().join(dir);
            std::fs::create_dir_all(&dir).unwrap_or_else(|e| unreachable!("{e}"));
            if let Some(text) = text {
                std::fs::write(dir.join(file), text).unwrap_or_else(|e| unreachable!("{e}"));
            }
        }
        home
    }

    fn defaults(
        home: &Path,
        env: impl Fn(&str) -> Option<String>,
    ) -> (Option<String>, Option<String>) {
        let c = Catalog::read_from(&AgentHomes::under(Some(home), None, None), env);
        (c.codex_default, c.claude_default)
    }

    #[test]
    fn defaults_come_from_each_agents_model_key() {
        let home = scratch_home(
            Some(
                "model = \"nova-3\"\nmodel_reasoning_effort = \"high\"\n[profiles.x]\nmodel = \"vega-2\"\n",
            ),
            Some(r#"{"model": "opus", "permissions": {"allow": []}}"#),
        );
        assert_eq!(
            defaults(home.path(), |_| None),
            (Some("nova-3".into()), Some("opus".into()))
        );
    }

    #[test]
    fn missing_malformed_or_keyless_settings_leave_the_default_unknown() {
        let missing = scratch_home(None, None);
        assert_eq!(defaults(missing.path(), |_| None), (None, None));
        let malformed = scratch_home(Some("model = "), Some("{\"model\": "));
        assert_eq!(defaults(malformed.path(), |_| None), (None, None));
        let keyless = scratch_home(
            Some("[profiles.x]\nmodel = \"vega-2\"\n"),
            Some(r#"{"env": {"model": "opus"}}"#),
        );
        assert_eq!(defaults(keyless.path(), |_| None), (None, None));
        let unpassable = scratch_home(Some("model = 3"), Some(r#"{"model": "two words"}"#));
        assert_eq!(defaults(unpassable.path(), |_| None), (None, None));
        let nowhere = Catalog::read_from(&AgentHomes::default(), |_| None);
        assert_eq!(nowhere.models(Agent::Codex), Err(&CacheProblem::Missing));
        assert_eq!(
            (nowhere.codex_default, nowhere.claude_default),
            (None, None)
        );
    }

    #[test]
    fn the_environment_wins_over_settings_and_files_stay_untouched() {
        let home = scratch_home(Some("model = \"nova-3\"\n"), Some(r#"{"model": "opus"}"#));
        let listing = |h: &Path| {
            let mut all: Vec<_> = [".codex", ".claude"]
                .iter()
                .flat_map(|d| std::fs::read_dir(h.join(d)).into_iter().flatten())
                .filter_map(|e| e.ok().map(|e| e.path()))
                .map(|p| (std::fs::read(&p).ok(), p))
                .collect();
            all.sort_by(|a, b| a.1.cmp(&b.1));
            all
        };
        let before = listing(home.path());
        let env = |k: &str| (k == "ANTHROPIC_MODEL").then(|| "claude-sonnet-5-5".to_owned());
        assert_eq!(
            defaults(home.path(), env),
            (Some("nova-3".into()), Some("claude-sonnet-5-5".into()))
        );
        assert_eq!(listing(home.path()), before, "nothing written or added");
        let codex_home = home.path().join("elsewhere");
        let moved = AgentHomes::under(Some(home.path()), Some(codex_home.clone()), None);
        assert_eq!(
            moved.codex,
            Some(codex_home),
            "CODEX_HOME moves Codex's folder"
        );
        assert_eq!(moved.claude, Some(home.path().join(".claude")));
    }

    #[test]
    fn claude_config_dir_moves_where_its_settings_are_read() {
        let home = scratch_home(None, Some(r#"{"model": "opus"}"#));
        let other = home.path().join("other-claude");
        std::fs::create_dir_all(&other).unwrap_or_else(|e| unreachable!("{e}"));
        let read = |homes: &AgentHomes| Catalog::read_from(homes, |_| None).claude_default;
        let moved = AgentHomes::under(Some(home.path()), None, Some(other.clone()));
        assert_eq!(read(&moved), None, "~/.claude is not the active settings");
        std::fs::write(other.join("settings.json"), r#"{"model": "haiku"}"#)
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(read(&moved).as_deref(), Some("haiku"));
        assert_eq!(
            read(&AgentHomes::under(Some(home.path()), None, None)).as_deref(),
            Some("opus")
        );
    }

    #[test]
    fn a_claude_default_alias_is_shown_as_its_full_id() {
        let env = |k: &str| match k {
            "ANTHROPIC_MODEL" => Some("opus".to_owned()),
            "ANTHROPIC_DEFAULT_OPUS_MODEL" => Some("claude-opus-5-5".to_owned()),
            _ => None,
        };
        let c = Catalog::read_from(&AgentHomes::default(), env);
        assert_eq!(c.default_of(Agent::Claude), Some("opus"));
        assert_eq!(
            c.default_shown(Agent::Claude).as_deref(),
            Some("claude-opus-5-5")
        );
        let bare = Catalog::read_from(&AgentHomes::default(), |k| {
            (k == "ANTHROPIC_MODEL").then(|| "opus".to_owned())
        });
        assert_eq!(bare.default_shown(Agent::Claude).as_deref(), Some("opus"));
        assert_eq!(bare.default_shown(Agent::Codex), None);
    }
}
