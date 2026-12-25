//! `kitchn config get` and `kitchn config set`: one setting by its key, in
//! the file `kitchn setup` writes and under the same rules.
//!
//! A key is the setting's path in that file: `minFreeGb`,
//! `stations.cook.model`, or a project's own, `<project>.reviewGuide`
//! (`projects.<project>.reviewGuide` in full). The settings' types say which
//! keys exist and which values fit: nothing here lists them.

use std::fmt;

use anyhow::{Context as _, Result, bail};
use kitchn_core::{Config, Home, ProjectConfig};
use serde_json::{Map, Value};

use crate::memory::Caller;

/// The settings' field that holds the projects' own.
const PROJECTS: &str = "projects";

/// A project's field whose change makes its commit identity stale.
const GH_USER: &str = "ghUser";

/// Whose setting a key names.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Scope {
    /// Every project's.
    Global,
    /// This project's own.
    Project(String),
}

/// A setting that exists: whose it is, and its path there.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Key {
    scope: Scope,
    fields: Vec<String>,
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Scope::Project(name) = &self.scope {
            write!(f, "{name}.")?;
        }
        f.write_str(&self.fields.join("."))
    }
}

impl Key {
    /// `text` as a key of `config`. The first field of a global setting
    /// wins over a project of that name; a project's name may hold dots.
    fn parse(text: &str, config: &Config, projects: &[String]) -> Result<Self> {
        let unknown = || {
            format!(
                "{text:?} is no setting: give one such as minFreeGb, stations.cook.model or <project>.reviewGuide (kitchn config shows the file)"
            )
        };
        let rest = text.strip_prefix("projects.");
        if rest.is_none() {
            let key = Self {
                scope: Scope::Global,
                fields: fields_of(text),
            };
            let first = key.fields.first().map(String::as_str);
            // The projects' settings are set one at a time.
            if first == Some(PROJECTS) {
                bail!("{}", unknown());
            }
            if first.is_some_and(|f| known(config, &[f])) {
                if !key.exists(config) {
                    bail!("{}", unknown());
                }
                return Ok(key);
            }
        }
        let text = rest.unwrap_or(text);
        // The longest name first: `acme.web` before `acme`.
        let split = text
            .rmatch_indices('.')
            .filter_map(|(at, _)| Some((text.get(..at)?, text.get(at.saturating_add(1)..)?)))
            .find(|(name, _)| projects.iter().any(|p| p == name));
        let Some((name, field)) = split else {
            bail!(
                "{}; the projects here: {}",
                unknown(),
                if projects.is_empty() {
                    "none".to_owned()
                } else {
                    projects.join(", ")
                }
            );
        };
        let key = Self {
            scope: Scope::Project(name.to_owned()),
            fields: fields_of(field),
        };
        if !key.exists(config) {
            bail!(
                "{field:?} is no setting of a project: {name} takes it from the global settings, or it does not exist"
            );
        }
        Ok(key)
    }

    /// Its path in the settings file.
    fn path(&self) -> Vec<&str> {
        let project = match &self.scope {
            Scope::Global => None,
            Scope::Project(name) => Some([PROJECTS, name.as_str()]),
        };
        project
            .into_iter()
            .flatten()
            .chain(self.fields.iter().map(String::as_str))
            .collect()
    }

    fn exists(&self, config: &Config) -> bool {
        known(config, &self.path())
    }

    /// Refuses `caller` a setting that is not its own to change: the owner
    /// sets any, a sous-chef its project's.
    fn allow(&self, caller: &Caller) -> Result<()> {
        match (caller, &self.scope) {
            (Caller::Owner, _) => Ok(()),
            (Caller::SousChef { project }, Scope::Project(name)) if project == name => Ok(()),
            (Caller::SousChef { project }, Scope::Global | Scope::Project(_)) => bail!(
                "{project}'s sous-chef sets only its own project's settings ({project}.<key>): {self} is the owner's (kitchn ask)"
            ),
            (Caller::Worker(meta), _) => bail!(
                "{} cannot change settings: the owner or its sous-chef does",
                meta.id
            ),
        }
    }
}

fn fields_of(text: &str) -> Vec<String> {
    text.split('.').map(str::to_owned).collect()
}

/// `root` with `value` at `path`, its missing parents made; `None` when a
/// parent is no object.
fn with(root: &Value, path: &[&str], value: Value) -> Option<Value> {
    let Some((first, rest)) = path.split_first() else {
        return Some(value);
    };
    let mut map = match root {
        Value::Object(map) => map.clone(),
        Value::Null => Map::new(),
        Value::Bool(_) | Value::Number(_) | Value::String(_) | Value::Array(_) => return None,
    };
    let below = map.get(*first).cloned().unwrap_or_default();
    map.insert((*first).to_owned(), with(&below, rest, value)?);
    Some(Value::Object(map))
}

/// The value at `path`, if any.
fn at<'a>(root: &'a Value, path: &[&str]) -> Option<&'a Value> {
    path.iter().try_fold(root, |v, field| v.get(field))
}

/// Whether the settings have a field at `path`. serde takes anything for a
/// field it does not know, and no field takes both a boolean and an object.
fn known(config: &Config, path: &[&str]) -> bool {
    let Ok(stored) = serde_json::to_value(config) else {
        return false;
    };
    [Value::Bool(true), Value::Object(Map::new())]
        .into_iter()
        .filter_map(|probe| with(&stored, path, probe))
        .any(|probed| serde_json::from_value::<Config>(probed).is_err())
}

/// `config` with `key` set to `text`: JSON when the setting's type takes it
/// so (`20`, `true`, `["a"]`, `null` to unset), else the text itself.
fn changed(config: &Config, key: &Key, text: &str) -> Result<Config> {
    let stored = serde_json::to_value(config)?;
    let json = serde_json::from_str::<Value>(text).ok();
    let mut refused = None;
    for value in json.into_iter().chain([Value::String(text.to_owned())]) {
        let Some(edited) = with(&stored, &key.path(), value) else {
            bail!("{key} is no setting");
        };
        match serde_json::from_value::<Config>(edited) {
            Ok(config) => {
                config
                    .validate()
                    .with_context(|| format!("{key} cannot be {text:?}"))?;
                return Ok(tidied(config, key));
            }
            // The first says what the type wanted of the value as typed.
            Err(e) => refused = refused.or(Some(e)),
        }
    }
    let why = refused.map(|e| e.to_string()).unwrap_or_default();
    bail!("{key} cannot be {text:?}: {why}")
}

/// `config`, with a project that overrides nothing left out, as setup
/// leaves it.
fn tidied(mut config: Config, key: &Key) -> Config {
    if let Scope::Project(name) = &key.scope
        && config.projects.get(name) == Some(&ProjectConfig::default())
    {
        config.projects.remove(name);
    }
    config
}

/// `value` as a terminal and a script read it: a string bare, the rest JSON.
fn shown(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::Array(_) | Value::Object(_) => {
            value.to_string()
        }
    }
}

/// `key`'s value as stored: a project's own, else the global one it takes.
/// `None` when it is not set.
fn value_of(config: &Config, key: &Key) -> Result<Option<Value>> {
    let stored = serde_json::to_value(config)?;
    let own = at(&stored, &key.path()).cloned();
    let Scope::Project(name) = &key.scope else {
        return Ok(own);
    };
    let fields: Vec<&str> = key.fields.iter().map(String::as_str).collect();
    let merged = serde_json::to_value(config.for_project(name))?;
    Ok(at(&merged, &fields).cloned().or(own))
}

/// What [`set_in`] did.
#[derive(Debug, PartialEq, Eq)]
struct Set {
    key: Key,
    /// Its value before: a project's own only.
    was: Option<Value>,
    /// Its value now.
    now: Option<Value>,
}

impl Set {
    fn line(&self) -> String {
        let said = |v: &Option<Value>| v.as_ref().map_or_else(|| "unset".to_owned(), shown);
        if self.was == self.now {
            return format!("{} is {} already", self.key, said(&self.now));
        }
        format!(
            "{}: {} (was {})",
            self.key,
            said(&self.now),
            said(&self.was)
        )
    }
}

/// Sets `key` to `text` in `home`'s settings for `caller`.
///
/// # Errors
/// When the settings cannot be read or saved, there is no such setting, the
/// value does not fit it, or it is not `caller`'s to change. Nothing is
/// written then.
fn set_in(home: &Home, caller: &Caller, projects: &[String], key: &str, text: &str) -> Result<Set> {
    // Two of these at once keep each other's change.
    let _held = home.lock()?;
    let config = Config::read(home)?;
    let key = Key::parse(key, &config, projects)?;
    key.allow(caller)?;
    let mut new = changed(&config, &key, text)?;
    // Another account: who its commits are by is inferred again, as setup
    // does.
    if let Scope::Project(name) = &key.scope
        && key.fields == [GH_USER]
        && let Some(p) = new.projects.get_mut(name)
        && config.projects.get(name).and_then(|o| o.gh_user.as_ref()) != p.gh_user.as_ref()
    {
        p.commit = None;
    }
    let new = tidied(new, &key);
    let stored = |c: &Config| -> Result<Option<Value>> {
        Ok(at(&serde_json::to_value(c)?, &key.path()).cloned())
    };
    let set = Set {
        was: stored(&config)?,
        now: stored(&new)?,
        key,
    };
    if new != config {
        new.save(home)?;
    }
    Ok(set)
}

/// The projects a key may name: those kitchn knows, and those the settings
/// already have.
fn projects(home: &Home, config: &Config) -> Vec<String> {
    let mut names = crate::board::known_projects(home);
    names.extend(config.projects.keys().cloned());
    names.sort();
    names.dedup();
    names
}

/// `kitchn config get <key>`: the value alone on stdout, for scripts; what
/// is not set is said on stderr.
pub fn run_get(key: &str) -> Result<()> {
    let home = Home::from_env()?;
    let config = Config::read(&home)?;
    let key = Key::parse(key, &config, &projects(&home, &config))?;
    match value_of(&config, &key)? {
        Some(value) => println!("{}", shown(&value)),
        None => eprintln!("kitchn: {key} is not set: kitchn's default applies, if it has one"),
    }
    Ok(())
}

/// `kitchn config set <key> <value>`.
pub fn run_set(key: &str, value: &str) -> Result<()> {
    let home = Home::from_env()?;
    let caller = Caller::here(&home)?;
    let known = projects(&home, &Config::read(&home)?);
    let set = set_in(&home, &caller, &known, key, value)?;
    // Settled before anything is printed: nobody may read that.
    let settled = match &set.key.scope {
        Scope::Project(name) if set.was != set.now && set.key.fields == [GH_USER] => {
            crate::identity::settle_project(&home, name)
        }
        Scope::Project(_) | Scope::Global => None,
    };
    let named = if set.was != set.now && set.key.fields == [GH_USER] {
        crate::sous::name_accounts(&home)
    } else {
        Ok(())
    };
    println!("{}", set.line());
    if set.was == set.now {
        return Ok(());
    }
    println!("saved {}", Config::path(&home).display());
    if let Some(line) = settled {
        println!("{line}");
    }
    // The setting is saved all the same.
    named
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = r#"{"owner":"Dana","branchPrefix":"dana/","minFreeGb":40,
        "skills":["drafting"],"stations":{"cook":{"agent":"claude"}},
        "projects":{"acme":{"ghUser":"dana-acme","commit":{"name":"Dana","email":"d@acme.test"}}}}"#;

    fn house() -> (tempfile::TempDir, Home) {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        std::fs::write(Config::path(&home), FILE).unwrap_or_else(|e| unreachable!("{e}"));
        (tmp, home)
    }

    fn names() -> Vec<String> {
        ["acme", "acme.web", "shop"].map(str::to_owned).to_vec()
    }

    fn set(home: &Home, key: &str, value: &str) -> Result<String> {
        set_in(home, &Caller::Owner, &names(), key, value).map(|s| s.line())
    }

    fn get(home: &Home, key: &str) -> Option<String> {
        let config = Config::read(home).unwrap_or_else(|e| unreachable!("{e}"));
        let key = Key::parse(key, &config, &names()).unwrap_or_else(|e| unreachable!("{e}"));
        value_of(&config, &key)
            .unwrap_or_else(|e| unreachable!("{e}"))
            .map(|v| shown(&v))
    }

    fn refusal<T>(r: Result<T>) -> String {
        r.err().map(|e| format!("{e:#}")).unwrap_or_default()
    }

    fn file(home: &Home) -> String {
        std::fs::read_to_string(Config::path(home)).unwrap_or_default()
    }

    #[test]
    fn a_setting_is_saved_with_its_type_and_read_back() {
        let (_t, home) = house();
        for (key, value, line) in [
            ("minFreeGb", "20", "minFreeGb: 20 (was 40)"),
            ("askGuard", "false", "askGuard: false (was true)"),
            (
                "acme.reviewGuide",
                "team-review",
                "acme.reviewGuide: team-review (was unset)",
            ),
            (
                "shop.stations.cook.model",
                "opus",
                "shop.stations.cook.model: opus (was unset)",
            ),
            (
                "acme.web.skills",
                r#"["a","b"]"#,
                r#"acme.web.skills: ["a","b"] (was unset)"#,
            ),
            (
                "projects.acme.localCheckMinutes",
                "5",
                "acme.localCheckMinutes: 5 (was unset)",
            ),
            // Text settings that read as JSON stay text.
            (
                "headlessBudgetUsd",
                "2.50",
                "headlessBudgetUsd: 2.50 (was unset)",
            ),
            (
                "shop.checkCommand",
                "true",
                "shop.checkCommand: true (was unset)",
            ),
        ] {
            assert_eq!(set(&home, key, value).ok().as_deref(), Some(line));
            assert_eq!(get(&home, key).as_deref(), Some(value), "{key}");
        }
        let c = Config::read(&home).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            (c.min_free_gb, c.ask_guard, c.owner.as_str()),
            (20, false, "Dana")
        );
        let shop = c
            .projects
            .get("shop")
            .and_then(|p| p.check_command.as_deref());
        assert_eq!(shop, Some("true"));
    }

    #[test]
    fn a_key_or_a_value_the_settings_do_not_have_changes_nothing() {
        let (_t, home) = house();
        for (key, value, why) in [
            ("minFreGb", "20", "is no setting"),
            ("", "20", "is no setting"),
            ("projects", "{}", "is no setting"),
            ("stations.cook.modle", "opus", "is no setting"),
            ("minFreeGb.x", "1", "is no setting"),
            (
                "nobody.reviewGuide",
                "x",
                "the projects here: acme, acme.web, shop",
            ),
            ("acme.minFreeGb", "20", "is no setting of a project"),
            (
                "minFreeGb",
                "lots",
                "minFreeGb cannot be \"lots\": invalid type",
            ),
            ("boardShare", "300", "integer `300`, expected u8"),
            ("minFreeGb", "null", "minFreeGb cannot be"),
            // Setup's own checks.
            ("landBatch", "0", "must be at least 1"),
            ("stations.cook.model", "a b", "is not a model name"),
            ("acme.ghUser", "-dana", "is not a GitHub login"),
            ("acme.reviewGuide", "two words", "is not a review guide"),
        ] {
            let said = refusal(set(&home, key, value));
            assert!(said.contains(why), "{key}={value}: {said}");
        }
        assert_eq!(file(&home), FILE);
    }

    #[test]
    fn null_unsets_and_a_project_left_with_nothing_goes() {
        let (_t, home) = house();
        assert!(set(&home, "shop.reviewGuide", "team").is_ok());
        assert_eq!(
            set(&home, "shop.reviewGuide", "null").ok().as_deref(),
            Some("shop.reviewGuide: unset (was team)")
        );
        assert!(!file(&home).contains("shop"), "{}", file(&home));
        assert_eq!(get(&home, "shop.reviewGuide"), None);
        assert_eq!(
            set(&home, "minFreeGb", "40").ok().as_deref(),
            Some("minFreeGb is 40 already")
        );
    }

    #[test]
    fn a_project_reads_the_global_value_it_does_not_set() {
        let (_t, home) = house();
        assert_eq!(
            get(&home, "acme.skills").as_deref(),
            Some(r#"["drafting"]"#)
        );
        assert_eq!(
            get(&home, "acme.stations.cook.agent").as_deref(),
            Some("claude")
        );
        assert_eq!(get(&home, "acme.ghUser").as_deref(), Some("dana-acme"));
        // None at all, over the global list.
        assert!(set(&home, "acme.skills", "[]").is_ok());
        assert_eq!(get(&home, "acme.skills").as_deref(), Some("[]"));
    }

    #[test]
    fn another_account_drops_the_old_ones_commit_identity() {
        let (_t, home) = house();
        let commit = |home: &Home| {
            let c = Config::read(home).unwrap_or_else(|e| unreachable!("{e}"));
            c.projects.get("acme").and_then(|p| p.commit.clone())
        };
        assert!(set(&home, "acme.ghUser", "dana-acme").is_ok());
        assert!(commit(&home).is_some(), "the same account keeps it");
        assert!(set(&home, "acme.ghUser", "dana-work").is_ok());
        assert_eq!(commit(&home), None);
    }

    #[test]
    fn a_sous_chef_sets_its_own_project_and_a_worker_nothing() {
        let (_t, home) = house();
        let sous = Caller::SousChef {
            project: "acme".into(),
        };
        let by = |caller: &Caller, key: &str| set_in(&home, caller, &names(), key, "20");
        for key in ["minFreeGb", "shop.localCheckMinutes"] {
            assert!(
                refusal(by(&sous, key)).contains("sets only its own"),
                "{key}"
            );
        }
        let cook: kitchn_core::TaskMeta = serde_json::from_value(serde_json::json!({
            "id": "acme-i1", "role": "cook", "repo": "o/acme", "root": "/r/acme",
            "agent": "claude",
        }))
        .unwrap_or_else(|e| unreachable!("{e}"));
        let cook = Caller::Worker(Box::new(cook));
        assert!(refusal(by(&cook, "acme.localCheckMinutes")).contains("acme-i1 cannot change"));
        assert_eq!(file(&home), FILE);
        assert!(by(&sous, "acme.localCheckMinutes").is_ok());
    }
}
