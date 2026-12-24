//! The npm packages a lockfile installs: npm's, pnpm's, Yarn's and Bun's.
//!
//! pnpm's and Yarn's files are read by line: their tools write them in one
//! fixed layout. A file in a layout this does not know is an error, never a
//! file without packages.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

/// Which package manager wrote a lockfile, and in what form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// `package-lock.json`, `npm-shrinkwrap.json`.
    Npm,
    /// `pnpm-lock.yaml`.
    Pnpm,
    /// `yarn.lock`, of Yarn 1 or later.
    Yarn,
    /// `bun.lock`.
    Bun,
    /// `bun.lockb`, Bun's older binary form.
    BunBinary,
}

impl Kind {
    /// The kind of the file at `path`; `None` when it is no lockfile.
    #[must_use]
    pub fn of(path: &str) -> Option<Self> {
        match path.rsplit('/').next()? {
            "package-lock.json" | "npm-shrinkwrap.json" => Some(Self::Npm),
            "pnpm-lock.yaml" => Some(Self::Pnpm),
            "yarn.lock" => Some(Self::Yarn),
            "bun.lock" => Some(Self::Bun),
            "bun.lockb" => Some(Self::BunBinary),
            _ => None,
        }
    }
}

/// What a package is installed for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Scope {
    /// The lockfile does not say.
    Unknown,
    /// Development only.
    Dev,
    /// What runs in production needs it.
    Runtime,
}

impl fmt::Display for Scope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Unknown => "scope unknown",
            Self::Dev => "dev",
            Self::Runtime => "runtime",
        })
    }
}

/// A package as a lockfile installs it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Installed {
    /// Its name in the registry, whatever alias it is installed under.
    pub name: String,
    /// Its version, or where it comes from when that is not the registry.
    pub version: String,
    /// What it is for.
    pub scope: Scope,
}

/// Every package the lockfile `text` installs.
///
/// # Errors
/// When it is not in a layout kitchn reads.
pub fn read(kind: Kind, text: &str) -> Result<Vec<Installed>> {
    match kind {
        Kind::Npm => npm(text),
        Kind::Pnpm => pnpm(text),
        Kind::Yarn => yarn(text),
        Kind::Bun => bun(text),
        Kind::BunBinary => bail!("bun.lockb is binary (bun 1.2 and later write bun.lock)"),
    }
}

/// `lodash@4.17.20` or `@acme/ui@npm:1.0.0` as its name and the rest.
fn split_spec(spec: &str) -> Option<(&str, &str)> {
    // A scope's own `@` comes first.
    let at = spec.get(1..)?.find('@')?.checked_add(1)?;
    Some((spec.get(..at)?, spec.get(at..)?.strip_prefix('@')?))
}

/// The package `name` stands for when it is asked for as `wanted`: another
/// one for an alias (`npm:lodash@4.17.20`).
fn unalias<'a>(name: &'a str, wanted: &'a str) -> (&'a str, &'a str) {
    wanted
        .strip_prefix("npm:")
        .and_then(split_spec)
        .unwrap_or((name, wanted))
}

/// Everything that `roots` need, themselves included.
fn reached(roots: Vec<String>, needs: impl Fn(&str) -> Vec<String>) -> BTreeSet<String> {
    let mut seen = BTreeSet::new();
    let mut next = roots;
    while let Some(node) = next.pop() {
        if !seen.contains(&node) {
            next.extend(needs(&node));
            seen.insert(node);
        }
    }
    seen
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NpmLock {
    lockfile_version: u64,
    packages: Option<BTreeMap<String, NpmPackage>>,
    /// Version 1's tree; version 2 repeats `packages` in it.
    #[serde(default)]
    dependencies: BTreeMap<String, NpmNested>,
}

#[derive(Deserialize)]
struct NpmPackage {
    name: Option<String>,
    version: Option<String>,
    #[serde(default)]
    dev: bool,
    #[serde(default)]
    link: bool,
}

#[derive(Deserialize)]
struct NpmNested {
    version: String,
    #[serde(default)]
    dev: bool,
    #[serde(default)]
    dependencies: BTreeMap<String, NpmNested>,
}

const fn npm_scope(dev: bool) -> Scope {
    if dev { Scope::Dev } else { Scope::Runtime }
}

fn npm(text: &str) -> Result<Vec<Installed>> {
    let lock: NpmLock = serde_json::from_str(text).context("reading npm's lockfile")?;
    let Some(packages) = lock.packages else {
        if lock.lockfile_version != 1 {
            bail!(
                "npm's lockfile version {} without packages",
                lock.lockfile_version
            );
        }
        let mut all = Vec::new();
        npm_nested(&lock.dependencies, &mut all);
        return Ok(all);
    };
    Ok(packages
        .into_iter()
        .filter(|(_, p)| !p.link)
        .filter_map(|(path, p)| {
            // The project's own packages are not under node_modules.
            let (_, folder) = path.rsplit_once("node_modules/")?;
            Some(Installed {
                name: p.name.unwrap_or_else(|| folder.to_owned()),
                version: p.version.unwrap_or_default(),
                scope: npm_scope(p.dev),
            })
        })
        .collect())
}

fn npm_nested(tree: &BTreeMap<String, NpmNested>, all: &mut Vec<Installed>) {
    for (folder, p) in tree {
        let (name, version) = unalias(folder, &p.version);
        all.push(Installed {
            name: name.to_owned(),
            version: version.to_owned(),
            scope: npm_scope(p.dev),
        });
        npm_nested(&p.dependencies, all);
    }
}

/// How far a line is indented, and its `key: value`, both unquoted; `None`
/// for a blank line, a comment or a list's item.
fn yaml_entry(line: &str) -> Result<Option<(usize, &str, &str)>> {
    let body = line.trim_start();
    let indent = line.len().saturating_sub(body.len());
    let body = body.trim_end();
    if body.starts_with("? ") {
        bail!("a key too long for kitchn to read");
    }
    let quoted = ['\'', '"']
        .into_iter()
        .find_map(|q| body.strip_prefix(q)?.split_once(q));
    let entry = match quoted {
        Some((key, rest)) => rest.strip_prefix(':').map(|v| (key, v)),
        // A key may hold a colon of its own (a URL).
        None => body
            .split_once(": ")
            .or_else(|| body.strip_suffix(':').map(|key| (key, ""))),
    };
    Ok(entry
        .filter(|_| !body.starts_with(['#', '-']))
        .map(|(key, value)| (indent, key, value.trim().trim_matches(['\'', '"']))))
}

/// The part of pnpm's file a line is in.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PnpmPart {
    Importers,
    Packages,
    Snapshots,
    Other,
}

/// `key` without the peers it is installed beside: `a@1.0.0(b@2.0.0)`.
fn without_peers(key: &str) -> &str {
    key.split('(').next().unwrap_or(key)
}

/// The snapshot a dependency `name: value` is on: `value` alone for an
/// alias, which it names in full.
fn snapshot(name: &str, value: &str) -> String {
    match split_spec(without_peers(value)) {
        Some((other, _)) if !other.contains(':') => value.to_owned(),
        Some(_) | None => format!("{name}@{value}"),
    }
}

/// A package's name and version in its key: `/lodash/4.17.20` in version 5,
/// `/lodash@4.17.20` in 6, `lodash@4.17.20` in 9.
fn pnpm_key(key: &str, major: u32) -> Option<(&str, &str)> {
    let key = without_peers(key);
    let key = key.strip_prefix('/').unwrap_or(key);
    if major > 5 {
        return split_spec(key);
    }
    let (name, version) = key.rsplit_once('/')?;
    // `_` starts the peers there.
    Some((name, version.split('_').next()?))
}

fn pnpm(text: &str) -> Result<Vec<Installed>> {
    let mut major = None;
    let mut part = PnpmPart::Other;
    // Each package with its key, which its snapshots share.
    let mut all: Vec<(&str, Installed)> = Vec::new();
    // What the projects need, whether in production, and each snapshot's needs.
    let mut roots: Vec<(String, bool)> = Vec::new();
    let mut needs = BTreeMap::<String, Vec<String>>::new();
    let mut asked = false;
    let (mut node, mut wanted, mut dependency) = ("", false, "");
    for line in text.lines() {
        let Some((indent, key, value)) = yaml_entry(line)? else {
            continue;
        };
        if indent == 0 {
            if key == "lockfileVersion" {
                let version = value.split('.').next().and_then(|v| v.parse().ok());
                match version {
                    Some(v @ (5 | 6 | 7 | 9)) => major = Some(v),
                    Some(_) | None => bail!("pnpm's lockfile version {value} is not known"),
                }
            }
            part = match key {
                "importers" => PnpmPart::Importers,
                "packages" => PnpmPart::Packages,
                "snapshots" => PnpmPart::Snapshots,
                _ => PnpmPart::Other,
            };
            continue;
        }
        let runtime = matches!(key, "dependencies" | "optionalDependencies");
        match (part, indent) {
            (PnpmPart::Importers | PnpmPart::Snapshots, 2) => (node, wanted) = (key, false),
            (PnpmPart::Importers | PnpmPart::Snapshots, 4) => {
                wanted = runtime;
                asked = runtime || key == "devDependencies";
            }
            (PnpmPart::Importers, 6) => dependency = key,
            (PnpmPart::Importers, 8)
                if asked && key == "version" && !value.starts_with("link:") =>
            {
                roots.push((snapshot(dependency, value), wanted));
            }
            (PnpmPart::Snapshots, 6) if wanted && !value.starts_with("link:") => {
                let on = needs.entry(node.to_owned()).or_default();
                on.push(snapshot(key, value));
            }
            (PnpmPart::Packages, 2) => {
                let major = major.context("pnpm's lockfile does not start with its version")?;
                let (name, version) = pnpm_key(key, major).unwrap_or((key, ""));
                let package = Installed {
                    name: name.to_owned(),
                    version: version.to_owned(),
                    scope: Scope::Unknown,
                };
                all.push((key, package));
            }
            (PnpmPart::Packages, 4) => {
                if let Some((_, p)) = all.last_mut() {
                    match key {
                        "name" => value.clone_into(&mut p.name),
                        "version" => value.clone_into(&mut p.version),
                        "dev" => p.scope = npm_scope(value == "true"),
                        _ => {}
                    }
                }
            }
            (
                PnpmPart::Importers | PnpmPart::Packages | PnpmPart::Snapshots | PnpmPart::Other,
                _,
            ) => {}
        }
    }
    if major.is_none() {
        bail!("no lockfileVersion: not a pnpm lockfile");
    }
    // Version 9 flags no scope: its snapshots tell it.
    if major == Some(9) {
        let listed: BTreeSet<&str> = all.iter().map(|(key, _)| *key).collect();
        let missing = roots
            .iter()
            .map(|(root, _)| root)
            .chain(needs.values().flatten())
            .find(|key| !listed.contains(without_peers(key)));
        if let Some(key) = missing {
            bail!("incomplete: {key} is needed and not in its packages");
        }
        let roots = roots
            .into_iter()
            .filter_map(|(root, runtime)| runtime.then_some(root))
            .collect();
        let used: BTreeSet<String> = reached(roots, |n| needs.get(n).cloned().unwrap_or_default())
            .iter()
            .map(|key| without_peers(key).to_owned())
            .collect();
        for (key, p) in &mut all {
            p.scope = npm_scope(!used.contains(*key));
        }
    }
    Ok(all.into_iter().map(|(_, p)| p).collect())
}

fn yarn(text: &str) -> Result<Vec<Installed>> {
    let first = text.lines().any(|l| l.trim_end() == "# yarn lockfile v1");
    if !first && !text.lines().any(|l| l.trim_end() == "__metadata:") {
        bail!("neither Yarn 1's header nor __metadata: not a yarn.lock kitchn reads");
    }
    let mut all: Vec<Installed> = Vec::new();
    let mut name = None;
    for line in text.lines() {
        if line.starts_with("? ") {
            bail!("a key too long for kitchn to read");
        }
        if !line.starts_with([' ', '#']) {
            // `lodash@^4.0.0, lodash@^4.17.0:`, quoted as a whole or each.
            name = line
                .trim_start_matches('"')
                .split([',', '"'])
                .next()
                .map(|spec| spec.trim_end_matches(':'))
                .and_then(split_spec)
                .filter(|(_, range)| !range.starts_with("workspace:"))
                .map(|(name, range)| unalias(name, range).0);
        } else if let Some(version) = line.strip_prefix("  version")
            && let Some(name) = name
        {
            all.push(Installed {
                name: name.to_owned(),
                version: version.trim_matches([':', ' ', '"']).to_owned(),
                scope: Scope::Unknown,
            });
        }
    }
    Ok(all)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BunLock {
    #[serde(rename = "lockfileVersion")]
    _version: u64,
    workspaces: BTreeMap<String, BunNeeds>,
    /// Each a list: the package's `name@version`, then what its source needs
    /// kept, its own dependencies in the one object.
    #[serde(default)]
    packages: BTreeMap<String, Vec<serde_json::Value>>,
}

/// What a workspace or a package needs in production.
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct BunNeeds {
    name: Option<String>,
    dependencies: BTreeMap<String, serde_json::Value>,
    optional_dependencies: BTreeMap<String, serde_json::Value>,
    peer_dependencies: BTreeMap<String, serde_json::Value>,
}

impl BunNeeds {
    /// Their keys in `packages`, for the package or workspace at `at`: the
    /// nearest copy, as `node_modules` folders resolve.
    fn keys(&self, at: &str, packages: &BTreeMap<String, Vec<serde_json::Value>>) -> Vec<String> {
        let mut above = vec![String::new()];
        let mut folder = String::new();
        for part in at.split('/').filter(|p| !p.is_empty()) {
            folder.push_str(part);
            folder.push('/');
            // `@acme/ui` is one folder.
            if !part.starts_with('@') {
                above.push(folder.clone());
            }
        }
        [
            &self.dependencies,
            &self.optional_dependencies,
            &self.peer_dependencies,
        ]
        .into_iter()
        .flat_map(BTreeMap::keys)
        .filter_map(|name| {
            above
                .iter()
                .rev()
                .map(|folder| format!("{folder}{name}"))
                .find(|key| packages.contains_key(key))
        })
        .collect()
    }
}

/// `text`, Bun's JSON, without the commas it leaves before a closing bracket.
fn strict_json(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let (mut quoted, mut escaped) = (false, false);
    for (at, c) in text.char_indices() {
        if quoted {
            quoted = escaped || c != '"';
            escaped = !escaped && c == '\\';
        } else if c == '"' {
            quoted = true;
        } else if c == ','
            && text
                .get(at.saturating_add(1)..)
                .is_some_and(|rest| rest.trim_start().starts_with(['}', ']']))
        {
            continue;
        }
        out.push(c);
    }
    out
}

fn bun(text: &str) -> Result<Vec<Installed>> {
    let lock: BunLock =
        serde_json::from_str(&strict_json(text)).context("reading Bun's lockfile")?;
    let mut needs = BTreeMap::new();
    for (key, entry) in &lock.packages {
        let own = match entry.iter().find(|v| v.is_object()) {
            Some(v) => BunNeeds::deserialize(v).with_context(|| format!("reading {key}"))?,
            None => BunNeeds::default(),
        };
        needs.insert(key.as_str(), own.keys(key, &lock.packages));
    }
    let roots = lock
        .workspaces
        .values()
        .flat_map(|w| w.keys(w.name.as_deref().unwrap_or_default(), &lock.packages))
        .collect();
    let used = reached(roots, |n| needs.get(n).cloned().unwrap_or_default());
    lock.packages
        .iter()
        .filter_map(|(key, entry)| {
            let spec = entry.first().and_then(serde_json::Value::as_str);
            let Some((name, version)) = spec.and_then(split_spec) else {
                return Some(Err(anyhow::anyhow!("{key} names no package and version")));
            };
            (!version.starts_with("workspace:")).then(|| {
                Ok(Installed {
                    name: name.to_owned(),
                    version: version.to_owned(),
                    scope: npm_scope(!used.contains(key)),
                })
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `text`'s packages as `name version scope`, sorted.
    fn installs(kind: Kind, text: &str) -> Vec<String> {
        let mut all: Vec<String> = read(kind, text)
            .unwrap_or_else(|e| unreachable!("{e:#}"))
            .into_iter()
            .map(|p| format!("{} {} {}", p.name, p.version, p.scope))
            .collect();
        all.sort();
        all
    }

    #[test]
    fn lockfiles_are_known_by_their_name() {
        assert_eq!(Kind::of("package-lock.json"), Some(Kind::Npm));
        assert_eq!(Kind::of("apps/web/pnpm-lock.yaml"), Some(Kind::Pnpm));
        assert_eq!(Kind::of("a/yarn.lock"), Some(Kind::Yarn));
        assert_eq!(Kind::of("bun.lock"), Some(Kind::Bun));
        assert_eq!(Kind::of("bun.lockb"), Some(Kind::BunBinary));
        assert_eq!(Kind::of("my-yarn.lock"), None);
        assert_eq!(Kind::of(""), None);
    }

    #[test]
    fn npm_reads_copies_aliases_and_scopes() {
        let lock = r#"{"lockfileVersion": 3, "packages": {
            "": {"name": "shop", "version": "1.0.0"},
            "packages/ui": {"version": "0.1.0"},
            "node_modules/ui": {"resolved": "packages/ui", "link": true},
            "node_modules/lodash": {"version": "4.17.21"},
            "node_modules/old": {"name": "lodash", "version": "4.17.20", "dev": true},
            "node_modules/a/node_modules/@acme/x": {"version": "2.0.0", "devOptional": true}}}"#;
        assert_eq!(
            installs(Kind::Npm, lock),
            [
                "@acme/x 2.0.0 runtime",
                "lodash 4.17.20 dev",
                "lodash 4.17.21 runtime"
            ]
        );
    }

    #[test]
    fn npm_version_1_nests_its_packages() {
        let lock = r#"{"lockfileVersion": 1, "dependencies": {
            "a": {"version": "1.0.0", "dependencies": {"lodash": {"version": "4.17.20"}}},
            "old": {"version": "npm:lodash@3.0.0", "dev": true}}}"#;
        assert_eq!(
            installs(Kind::Npm, lock),
            [
                "a 1.0.0 runtime",
                "lodash 3.0.0 dev",
                "lodash 4.17.20 runtime"
            ]
        );
    }

    #[test]
    fn pnpm_9_finds_the_scope_through_the_snapshots() {
        let lock = "lockfileVersion: '9.0'

importers:

  .:
    dependencies:
      '@acme/ui':
        specifier: ^1.0.0
        version: 1.0.0(react@19.0.0)
      fork:
        specifier: github:acme/fork
        version: https://codeload.github.com/acme/fork/tar.gz/abc
      old:
        specifier: npm:lodash@3.0.0
        version: lodash@3.0.0
    devDependencies:
      mocha:
        specifier: ^9.0.0
        version: 9.0.0

packages:

  '@acme/ui@1.0.0':
    resolution: {integrity: sha512-a==}
    peerDependencies:
      react: '*'

  fork@https://codeload.github.com/acme/fork/tar.gz/abc:
    resolution: {tarball: https://codeload.github.com/acme/fork/tar.gz/abc}
    version: 2.0.0

  lodash@3.0.0:
    resolution: {integrity: sha512-b==}

  lodash@4.17.20:
    resolution: {integrity: sha512-c==}

  lodash@4.17.21:
    resolution: {integrity: sha512-d==}

  mocha@9.0.0:
    resolution: {integrity: sha512-e==}

snapshots:

  '@acme/ui@1.0.0(react@19.0.0)':
    dependencies:
      lodash: 4.17.20
    transitivePeerDependencies:
      - supports-color

  fork@https://codeload.github.com/acme/fork/tar.gz/abc: {}

  lodash@3.0.0: {}

  lodash@4.17.20: {}

  lodash@4.17.21: {}

  mocha@9.0.0:
    dependencies:
      lodash: 4.17.21
";
        assert_eq!(
            installs(Kind::Pnpm, lock),
            [
                "@acme/ui 1.0.0 runtime",
                "fork 2.0.0 runtime",
                "lodash 3.0.0 runtime",
                "lodash 4.17.20 runtime",
                "lodash 4.17.21 dev",
                "mocha 9.0.0 dev"
            ]
        );
    }

    #[test]
    fn a_pnpm_file_without_a_package_it_needs_is_refused() {
        let lock = |group: &str, version: &str, rest: &str| {
            let text = format!(
                "lockfileVersion: '9.0'\n\nimporters:\n\n  .:\n    {group}:\n      lodash:\n        specifier: ^4.17.0\n        version: {version}\n{rest}"
            );
            read(Kind::Pnpm, &text).map_err(|e| e.to_string())
        };
        let other = "\npackages:\n\n  lodash@4.17.21:\n    resolution: {integrity: a}\n";
        for group in ["dependencies", "devDependencies", "optionalDependencies"] {
            for rest in ["", other] {
                assert_eq!(
                    lock(group, "4.17.20", rest),
                    Err("incomplete: lodash@4.17.20 is needed and not in its packages".into()),
                    "{group}"
                );
            }
        }
        // One that only another package needs.
        let nested = "\npackages:\n\n  lodash@4.17.21:\n    resolution: {integrity: a}\n\nsnapshots:\n\n  lodash@4.17.21:\n    dependencies:\n      a: 1.0.0\n";
        assert_eq!(
            lock("dependencies", "4.17.21", nested),
            Err("incomplete: a@1.0.0 is needed and not in its packages".into())
        );
        // Another project of the workspace is no package.
        assert_eq!(lock("dependencies", "link:../lodash", ""), Ok(Vec::new()));
    }

    #[test]
    fn older_pnpm_files_flag_the_scope() {
        let v6 = "lockfileVersion: '6.0'\n\npackages:\n\n  /@acme/ui@1.0.0(react@18.0.0):\n    resolution: {integrity: a}\n    dev: false\n\n  /lodash@4.17.20:\n    resolution: {integrity: b}\n    dev: true\n";
        assert_eq!(
            installs(Kind::Pnpm, v6),
            ["@acme/ui 1.0.0 runtime", "lodash 4.17.20 dev"]
        );
        let v5 = "lockfileVersion: 5.4\n\npackages:\n\n  /@acme/ui/1.0.0_react@17.0.2:\n    dev: false\n\n  /lodash/4.17.20:\n    dev: true\n";
        assert_eq!(installs(Kind::Pnpm, v5), installs(Kind::Pnpm, v6));
    }

    #[test]
    fn yarn_1_and_later_are_read() {
        let one = "# THIS IS AN AUTOGENERATED FILE.\n# yarn lockfile v1\n\n\n\"@acme/ui@^1.0.0\":\n  version \"1.0.0\"\n  dependencies:\n    lodash \"^4.17.0\"\n\nlodash@^4.0.0, lodash@^4.17.0:\n  version \"4.17.20\"\n  resolved \"https://registry.yarnpkg.com/lodash\"\n\n\"old@npm:lodash@3\":\n  version \"3.0.0\"\n";
        let expected = [
            "@acme/ui 1.0.0 scope unknown",
            "lodash 3.0.0 scope unknown",
            "lodash 4.17.20 scope unknown",
        ];
        assert_eq!(installs(Kind::Yarn, one), expected);
        let later = "__metadata:\n  version: 8\n\n\"@acme/ui@npm:^1.0.0\":\n  version: 1.0.0\n  resolution: \"@acme/ui@npm:1.0.0\"\n\n\"lodash@npm:^4.0.0, lodash@npm:^4.17.0\":\n  version: 4.17.20\n\n\"old@npm:lodash@3\":\n  version: 3.0.0\n\n\"shop@workspace:.\":\n  version: 0.0.0-use.local\n";
        assert_eq!(installs(Kind::Yarn, later), expected);
    }

    #[test]
    fn bun_resolves_the_nearest_copy() {
        let lock = r#"{
  "lockfileVersion": 1,
  "workspaces": {
    "": {
      "name": "shop",
      "dependencies": { "@acme/ui": "^1.0.0", },
      "devDependencies": { "mocha": "^9.0.0", "note": "a, }", },
    },
  },
  "packages": {
    "@acme/ui": ["@acme/ui@1.0.0", "", { "dependencies": { "lodash": "^4" } }, "sha512-a=="],
    "@acme/ui/lodash": ["lodash@4.17.20", "", {}, "sha512-b=="],
    "lodash": ["lodash@4.17.21", "", {}, "sha512-c=="],
    "mocha": ["mocha@9.0.0", "", { "dependencies": { "lodash": "^4" } }, "sha512-d=="],
    "web": ["web@workspace:apps/web"],
  }
}
"#;
        assert_eq!(
            installs(Kind::Bun, lock),
            [
                "@acme/ui 1.0.0 runtime",
                "lodash 4.17.20 runtime",
                "lodash 4.17.21 dev",
                "mocha 9.0.0 dev"
            ]
        );
    }

    #[test]
    fn a_lockfile_without_packages_is_empty() {
        for (kind, text) in [
            (Kind::Npm, r#"{"lockfileVersion": 3, "packages": {}}"#),
            (
                Kind::Pnpm,
                "lockfileVersion: '9.0'\n\nimporters:\n\n  .: {}\n",
            ),
            (Kind::Yarn, "# yarn lockfile v1\n\n\n"),
            (
                Kind::Bun,
                r#"{"lockfileVersion": 1, "workspaces": {"": {}}, "packages": {}}"#,
            ),
        ] {
            assert!(installs(kind, text).is_empty(), "{kind:?}");
        }
    }

    #[test]
    fn an_unknown_layout_is_an_error_not_an_empty_lockfile() {
        for (kind, text) in [
            (Kind::Npm, ""),
            (Kind::Npm, "{}"),
            (Kind::Npm, r#"{"lockfileVersion": 4}"#),
            (Kind::Pnpm, "packages:\n\n  lodash@4.17.20: {}\n"),
            (Kind::Pnpm, "lockfileVersion: '10.0'\n"),
            (
                Kind::Pnpm,
                "lockfileVersion: '9.0'\npackages:\n  ? a-long-key\n",
            ),
            (Kind::Yarn, "<<<<<<< HEAD\n"),
            (Kind::Bun, "{\"lockfileVersion\": 1"),
            (
                Kind::Bun,
                r#"{"lockfileVersion": 1, "workspaces": {}, "packages": {"a": []}}"#,
            ),
            (Kind::BunBinary, "#!/usr/bin/env bun"),
        ] {
            assert!(read(kind, text).is_err(), "{kind:?} {text}");
        }
    }
}
