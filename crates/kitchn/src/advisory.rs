//! `kitchn advisory <GHSA-id>`: the repositories of one GitHub owner that a
//! security advisory affects. Read only.
//!
//! Every repository's lockfiles are read at its default branch, which gives
//! the version in use. Open Dependabot alerts, where the token can read
//! them, add what the lockfiles do not show. A repository that could not be
//! read in full is listed as not checked, never as unaffected.

mod lockfile;
mod range;

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;
use std::str::FromStr;

use anyhow::{Context, Result, bail};
use kitchn_core::Home;
use serde::Deserialize;

use crate::code_host::CodeHost;
use crate::human::{Cell, Glyph, Look, Table};
use crate::repo::Repo;
use crate::util::Exit;
use lockfile::{Kind, Scope};
use range::Range;

/// The most repositories of an owner that are read.
const MOST_REPOSITORIES: usize = 1000;

/// An owner's repositories, archived ones left out. `gh repo list` takes no
/// host, so `GH_HOST` could send it to another one.
const REPOSITORIES: &str = "query($owner: String!, $endCursor: String) { \
    repositoryOwner(login: $owner) { \
    repositories(first: 100, after: $endCursor, isArchived: false, ownerAffiliations: [OWNER]) { \
    nodes { nameWithOwner defaultBranchRef { name } } \
    pageInfo { hasNextPage endCursor } } } }";

/// The largest lockfile read, in bytes.
const LARGEST_LOCKFILE: u64 = 50 * 1024 * 1024;

/// The exit code when some repository could not be checked.
const NOT_CHECKED: u8 = 1;

/// An advisory's id in GitHub's database: `GHSA-35jh-r3h4-6jhm`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GhsaId(String);

impl FromStr for GhsaId {
    type Err = anyhow::Error;

    fn from_str(text: &str) -> Result<Self> {
        let lower = text.trim().to_ascii_lowercase();
        let groups: Vec<&str> = lower.split('-').collect();
        let word = |g: &&str| g.len() == 4 && g.bytes().all(|b| b.is_ascii_alphanumeric());
        match groups.as_slice() {
            ["ghsa", a, b, c] if [a, b, c].into_iter().all(word) => {
                Ok(Self(format!("GHSA-{a}-{b}-{c}")))
            }
            _ => bail!("an advisory's id looks like GHSA-35jh-r3h4-6jhm"),
        }
    }
}

impl fmt::Display for GhsaId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A package as GitHub's advisories name it.
#[derive(Deserialize)]
struct PackageJson {
    ecosystem: String,
    name: String,
}

/// GitHub's answer about an advisory.
#[derive(Deserialize)]
struct AdvisoryJson {
    summary: String,
    severity: String,
    withdrawn_at: Option<String>,
    vulnerabilities: Vec<VulnerabilityJson>,
}

#[derive(Deserialize)]
struct VulnerabilityJson {
    package: PackageJson,
    vulnerable_version_range: String,
    first_patched_version: Option<String>,
}

/// One package's vulnerable versions.
#[derive(Debug)]
struct Weakness {
    package: String,
    range: Range,
    /// The first version without it, when there is one.
    patched: Option<String>,
}

/// What an advisory says of npm packages.
#[derive(Debug)]
struct Advisory {
    summary: String,
    severity: String,
    weaknesses: Vec<Weakness>,
}

impl Advisory {
    /// From GitHub's answer `json`.
    ///
    /// # Errors
    /// When it was withdrawn, names no npm package, or gives a range that
    /// cannot be read.
    fn parse(json: &str) -> Result<Self> {
        let a: AdvisoryJson = serde_json::from_str(json).context("reading the advisory")?;
        if let Some(at) = a.withdrawn_at {
            bail!("it was withdrawn at {}: nothing to fix", plain(&at));
        }
        let mut others = Vec::new();
        let mut weaknesses = Vec::new();
        for v in a.vulnerabilities {
            if v.package.ecosystem == "npm" {
                weaknesses.push(Weakness {
                    range: Range::parse(&v.vulnerable_version_range)?,
                    package: v.package.name,
                    patched: v.first_patched_version,
                });
            } else {
                others.push(plain(&v.package.ecosystem));
            }
        }
        if weaknesses.is_empty() {
            others.sort();
            others.dedup();
            bail!(
                "it names no npm package, the only kind kitchn reads lockfiles for (it is about: {})",
                if others.is_empty() {
                    "no package".to_owned()
                } else {
                    others.join(", ")
                }
            );
        }
        Ok(Self {
            summary: a.summary,
            severity: a.severity,
            weaknesses,
        })
    }

    /// The packages it names, each once.
    fn packages(&self) -> Vec<&str> {
        let mut names: Vec<&str> = self.weaknesses.iter().map(|w| w.package.as_str()).collect();
        names.sort_unstable();
        names.dedup();
        names
    }
}

/// A page of [`REPOSITORIES`].
#[derive(Deserialize)]
struct ReposPage {
    data: ReposData,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReposData {
    /// None when GitHub knows no such owner.
    repository_owner: Option<OwnerJson>,
}

#[derive(Deserialize)]
struct OwnerJson {
    repositories: ReposJson,
}

#[derive(Deserialize)]
struct ReposJson {
    nodes: Vec<ListedRepo>,
}

/// A repository of the owner's.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListedRepo {
    name_with_owner: String,
    /// None in a repository without commits.
    default_branch_ref: Option<BranchRef>,
}

#[derive(Deserialize)]
struct BranchRef {
    name: String,
}

/// The files of a commit.
#[derive(Deserialize)]
struct TreeJson {
    tree: Vec<TreeEntry>,
    truncated: bool,
}

#[derive(Deserialize)]
struct TreeEntry {
    path: String,
    sha: String,
    #[serde(rename = "type")]
    kind: String,
    size: Option<u64>,
}

/// An open Dependabot alert.
#[derive(Deserialize)]
struct AlertJson {
    dependency: DependencyJson,
    security_advisory: AlertAdvisoryJson,
}

#[derive(Deserialize)]
struct DependencyJson {
    package: PackageJson,
    manifest_path: String,
    scope: Option<AlertScope>,
}

#[derive(Deserialize)]
struct AlertAdvisoryJson {
    ghsa_id: String,
}

#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "lowercase")]
enum AlertScope {
    Development,
    Runtime,
    #[serde(other)]
    Other,
}

impl From<Option<AlertScope>> for Scope {
    fn from(scope: Option<AlertScope>) -> Self {
        match scope {
            Some(AlertScope::Development) => Self::Dev,
            Some(AlertScope::Runtime) => Self::Runtime,
            Some(AlertScope::Other) | None => Self::Unknown,
        }
    }
}

/// Where a vulnerable package is in use.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Place {
    manifest: String,
    package: String,
    /// `None` when only an alert says so.
    version: Option<String>,
}

/// What it is for there, and the version that fixes it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Use {
    scope: Scope,
    patched: Option<String>,
}

/// What was read of one repository.
#[derive(Debug, Default)]
struct Checked {
    uses: BTreeMap<Place, Use>,
    /// What could not be read or compared: it may be affected there.
    unread: Vec<String>,
    /// Whether its alerts were read; `None` when it has no npm package.
    alerts: Option<bool>,
}

impl Checked {
    /// Notes what the lockfile at `manifest` installs of `advisory`'s packages.
    fn installs(&mut self, manifest: &str, all: &[lockfile::Installed], advisory: &Advisory) {
        for p in all {
            let mut named = advisory
                .weaknesses
                .iter()
                .filter(|w| w.package == p.name)
                .peekable();
            if named.peek().is_none() {
                continue;
            }
            let Some(version) = range::version(&p.version) else {
                self.unread.push(format!(
                    "{manifest}: {} at {:?} cannot be compared with the advisory's versions",
                    p.name, p.version
                ));
                continue;
            };
            let Some(weakness) = named.find(|w| w.range.contains(&version)) else {
                continue;
            };
            let place = Place {
                manifest: manifest.to_owned(),
                package: p.name.clone(),
                version: Some(p.version.clone()),
            };
            let seen = self.uses.entry(place).or_insert_with(|| Use {
                scope: p.scope,
                patched: weakness.patched.clone(),
            });
            seen.scope = seen.scope.max(p.scope);
        }
    }

    /// Adds what the open `alerts` for `id` say: the scope of a use whose
    /// lockfile does not give it, and any use no lockfile showed.
    fn alerted(&mut self, alerts: Vec<AlertJson>, id: &GhsaId, advisory: &Advisory) {
        for a in alerts {
            let DependencyJson {
                package,
                manifest_path: manifest,
                scope,
            } = a.dependency;
            if a.security_advisory.ghsa_id != id.0 || package.ecosystem != "npm" {
                continue;
            }
            let scope = Scope::from(scope);
            let mut found = false;
            for (place, seen) in &mut self.uses {
                if place.manifest == manifest && place.package == package.name {
                    found = true;
                    if seen.scope == Scope::Unknown {
                        seen.scope = scope;
                    }
                }
            }
            if !found {
                let mut fixes = advisory
                    .weaknesses
                    .iter()
                    .filter(|w| w.package == package.name)
                    .map(|w| w.patched.clone());
                // With several ranges, which one it is in is not known.
                let patched = match (fixes.next(), fixes.next()) {
                    (Some(only), None) => only,
                    (Some(_) | None, _) => None,
                };
                let place = Place {
                    manifest,
                    package: package.name,
                    version: None,
                };
                self.uses.insert(place, Use { scope, patched });
            }
        }
    }
}

/// `text` as one part of a URL's path or query.
fn url_part(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(b));
        } else {
            out.push('%');
            for half in [b >> 4, b & 15] {
                let digit = char::from_digit(u32::from(half), 16).unwrap_or('0');
                out.push(digit.to_ascii_uppercase());
            }
        }
    }
    out
}

/// `text` from GitHub on one line, without what could drive a terminal.
fn plain(text: &str) -> String {
    text.replace(char::is_control, " ")
}

/// Reads the repository `slug` at `branch`.
///
/// # Errors
/// When its list of files cannot be read; what else cannot is in
/// [`Checked::unread`].
fn check(
    host: &CodeHost,
    slug: &str,
    branch: &str,
    id: &GhsaId,
    advisory: &Advisory,
) -> Result<Checked> {
    let endpoint = format!("repos/{slug}/git/trees/{}?recursive=1", url_part(branch));
    let files: TreeJson = serde_json::from_str(&host.gh_api(&[&endpoint])?)
        .with_context(|| format!("reading the files of {slug}"))?;
    let mut checked = Checked::default();
    if files.truncated {
        checked
            .unread
            .push("it has more files than GitHub lists at once".to_owned());
    }
    let (mut manifests, mut lockfiles) = (false, false);
    for file in &files.tree {
        // A vendored package's own lockfile installs nothing.
        if file.kind != "blob" || file.path.split('/').any(|p| p == "node_modules") {
            continue;
        }
        manifests |= file.path.rsplit('/').next() == Some("package.json");
        let Some(kind) = Kind::of(&file.path) else {
            continue;
        };
        lockfiles = true;
        match installed(host, slug, file, kind) {
            Ok(all) => checked.installs(&file.path, &all, advisory),
            Err(e) => checked
                .unread
                .push(format!("{}: {}", file.path, crate::human::short(&e))),
        }
    }
    if !manifests && !lockfiles {
        return Ok(checked);
    }
    if !lockfiles {
        checked
            .unread
            .push("it has a package.json and no lockfile".to_owned());
    }
    let alerts = alerts(host, slug, advisory);
    checked.alerts = Some(alerts.is_ok());
    // Without them the lockfiles stand alone: the report says so.
    if let Ok(alerts) = alerts {
        checked.alerted(alerts, id, advisory);
    }
    Ok(checked)
}

/// What the lockfile `file` of `slug` installs.
fn installed(
    host: &CodeHost,
    slug: &str,
    file: &TreeEntry,
    kind: Kind,
) -> Result<Vec<lockfile::Installed>> {
    if file.size.is_none_or(|size| size > LARGEST_LOCKFILE) {
        bail!("larger than {} MB", LARGEST_LOCKFILE / 1024 / 1024);
    }
    let text = host.gh_api(&[
        "-H",
        "Accept: application/vnd.github.raw+json",
        &format!("repos/{slug}/git/blobs/{}", file.sha),
    ])?;
    lockfile::read(kind, &text)
}

/// The open Dependabot alerts of `slug` for the packages of `advisory`.
fn alerts(host: &CodeHost, slug: &str, advisory: &Advisory) -> Result<Vec<AlertJson>> {
    let packages: Vec<String> = advisory.packages().into_iter().map(url_part).collect();
    let endpoint = format!(
        "repos/{slug}/dependabot/alerts?state=open&ecosystem=npm&per_page=100&package={}",
        packages.join(",")
    );
    // `--slurp`: one list of the pages, which gh else prints one by one.
    let json = host.gh_api(&["--paginate", "--slurp", &endpoint])?;
    let pages: Vec<Vec<AlertJson>> =
        serde_json::from_str(&json).with_context(|| format!("reading the alerts of {slug}"))?;
    Ok(pages.into_iter().flatten().collect())
}

/// What was found among an owner's repositories.
#[derive(Debug, Default)]
struct Scan {
    owner: String,
    /// How many repositories there are, archived ones left out.
    total: usize,
    /// The uses found, by repository.
    affected: BTreeMap<String, BTreeMap<Place, Use>>,
    /// Each repository not checked in full, and why.
    unread: Vec<(String, String)>,
    /// How many have npm packages, and of how many the alerts were read.
    npm: usize,
    alerts: usize,
}

impl Scan {
    fn add(&mut self, slug: &str, checked: Result<Checked>) {
        let slug = plain(slug);
        match checked {
            Ok(c) => {
                self.npm = self.npm.saturating_add(usize::from(c.alerts.is_some()));
                let read = c.alerts == Some(true);
                self.alerts = self.alerts.saturating_add(usize::from(read));
                let why = c.unread.iter().map(|why| (slug.clone(), plain(why)));
                self.unread.extend(why);
                if !c.uses.is_empty() {
                    self.affected.insert(slug, c.uses);
                }
            }
            Err(e) => {
                let why = plain(&crate::human::short(&e));
                self.unread.push((slug, why));
            }
        }
    }

    /// What the owner reads: the affected uses, then what was not checked.
    fn report(&self, look: &Look, id: &GhsaId, advisory: &Advisory) -> String {
        let clean = self.affected.is_empty() && self.unread.is_empty();
        let mut lines = vec![
            look.summary(
                if clean { Glyph::Done } else { Glyph::Warn },
                &format!(
                    "{id} affects {} of {}'s {} repositories{}",
                    self.affected.len(),
                    self.owner,
                    self.total,
                    match self.unread_repositories() {
                        0 => String::new(),
                        n => format!("; {n} not checked in full"),
                    }
                ),
            ),
            format!(
                "  {} ({})",
                plain(&advisory.summary),
                plain(&advisory.severity)
            ),
        ];
        for w in &advisory.weaknesses {
            lines.push(format!(
                "  {} {}, {}",
                plain(&w.package),
                plain(&w.range.to_string()),
                fix(w.patched.as_deref())
            ));
        }
        if !self.affected.is_empty() {
            let mut table = Table::default();
            for (slug, uses) in &self.affected {
                for (place, seen) in uses {
                    let version = place.version.as_deref().unwrap_or("(version not read)");
                    table.row(vec![
                        Cell::new(slug.as_str()),
                        Cell::new(plain(&format!("{} {version}", place.package))),
                        Cell::new(seen.scope.to_string()),
                        Cell::new(plain(&place.manifest)),
                        Cell::new(fix(seen.patched.as_deref())),
                    ]);
                }
            }
            lines.extend([String::new(), look.section("affected")]);
            lines.extend(table.lines(look, 2));
        }
        if !self.unread.is_empty() {
            lines.extend([
                String::new(),
                look.section("not checked (they may be affected)"),
            ]);
            lines.extend(
                self.unread
                    .iter()
                    .map(|(slug, why)| format!("  {slug}: {why}")),
            );
        }
        lines.push(String::new());
        if self.alerts < self.npm {
            lines.push(format!(
                "Dependabot alerts were read in {} of the {} repositories with npm packages; the others by their lockfiles alone.",
                self.alerts, self.npm
            ));
        }
        lines.push("No repository, pull request or task was changed or started.".to_owned());
        let mut text = lines.join("\n");
        text.push('\n');
        text
    }

    /// How many repositories are in `unread`, which lists each one's reasons
    /// together.
    fn unread_repositories(&self) -> usize {
        let mut slugs: Vec<&str> = self.unread.iter().map(|(slug, _)| slug.as_str()).collect();
        slugs.dedup();
        slugs.len()
    }
}

/// The version that fixes a package, in words.
fn fix(patched: Option<&str>) -> String {
    patched.map_or_else(
        || "no single patched version".to_owned(),
        |v| format!("patched in {}", plain(v)),
    )
}

/// Reads every repository of `owner` that is not archived.
fn scan(host: &CodeHost, owner: &str, id: &GhsaId, advisory: &Advisory) -> Result<Scan> {
    let json = host.gh_api(&[
        "graphql",
        "--paginate",
        "--slurp",
        "-f",
        &format!("owner={owner}"),
        "-f",
        &format!("query={REPOSITORIES}"),
    ])?;
    let pages: Vec<ReposPage> =
        serde_json::from_str(&json).with_context(|| format!("reading {owner}'s repositories"))?;
    let mut repos = Vec::new();
    for page in pages {
        let found = page.data.repository_owner;
        let found = found.with_context(|| format!("GitHub shows no owner {owner}"))?;
        repos.extend(found.repositories.nodes);
    }
    repos.sort_by(|a, b| a.name_with_owner.cmp(&b.name_with_owner));
    if repos.len() > MOST_REPOSITORIES {
        bail!("{owner} has more than {MOST_REPOSITORIES} repositories: kitchn reads no more");
    }
    let mut scan = Scan {
        owner: owner.to_owned(),
        total: repos.len(),
        ..Scan::default()
    };
    eprintln!("Reading the lockfiles of {} repositories", repos.len());
    for r in repos {
        let branch = r.default_branch_ref.map(|b| b.name);
        // Without a branch it has no commit, so nothing to install.
        if let Some(branch) = branch {
            let slug = &r.name_with_owner;
            scan.add(slug, check(host, slug, &branch, id, advisory));
        }
    }
    Ok(scan)
}

/// `kitchn advisory <GHSA-id>`.
///
/// # Errors
/// When a worker runs it, the repository is not on GitHub, or the advisory
/// or the list of repositories cannot be read; [`Exit`] when some
/// repository could not be checked.
pub fn run(id: &GhsaId, dir: &Path) -> Result<()> {
    crate::caller::require_lead(&Home::from_env()?, "kitchn advisory")?;
    let repo = Repo::resolve(dir)?;
    let owner = match &repo.host {
        CodeHost::GitHub { slug, .. } => slug.split('/').next().unwrap_or(slug),
        CodeHost::GitLab { .. } | CodeHost::Azure(_) | CodeHost::Local { .. } => bail!(
            "kitchn advisory reads GitHub only, and {} is not there",
            repo.name
        ),
    };
    let json = repo.host.gh_api(&[&format!("advisories/{id}")])?;
    let advisory = Advisory::parse(&json).with_context(|| id.to_string())?;
    let scan = scan(&repo.host, owner, id, &advisory)?;
    print!("{}", scan.report(&Look::stdout(), id, &advisory));
    if scan.unread.is_empty() {
        Ok(())
    } else {
        Err(Exit(NOT_CHECKED).into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_id_is_checked_and_written_one_way() {
        let id = |t: &str| t.parse::<GhsaId>().map(|i| i.to_string()).ok();
        let good = Some("GHSA-35jh-r3h4-6jhm".to_owned());
        assert_eq!(id("GHSA-35jh-r3h4-6jhm"), good);
        assert_eq!(id("ghsa-35JH-r3h4-6jhm"), good);
        for bad in [
            "",
            "CVE-2021-23337",
            "GHSA-35jh-r3h4",
            "GHSA-35jh-r3h4-6jh/",
        ] {
            assert_eq!(id(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn a_name_is_one_part_of_a_url() {
        assert_eq!(url_part("@acme/ui"), "%40acme%2Fui");
        assert_eq!(url_part("release/2.x"), "release%2F2.x");
        assert_eq!(url_part("é?&"), "%C3%A9%3F%26");
    }

    fn advisory(ecosystem: &str, withdrawn: Option<&str>) -> Result<Advisory> {
        Advisory::parse(
            &serde_json::json!({
                "summary": "Command injection", "severity": "high", "withdrawn_at": withdrawn,
                "vulnerabilities": [
                    {"package": {"ecosystem": "rubygems", "name": "lodash-rails"},
                     "vulnerable_version_range": "~> odd", "first_patched_version": null},
                    {"package": {"ecosystem": ecosystem, "name": "lodash"},
                     "vulnerable_version_range": "< 4.17.21", "first_patched_version": "4.17.21"}]
            })
            .to_string(),
        )
    }

    fn refusal(a: Result<Advisory>) -> String {
        a.err().map(|e| format!("{e:#}")).unwrap_or_default()
    }

    #[test]
    fn only_an_advisorys_npm_packages_count() {
        let a = advisory("npm", None).unwrap_or_else(|e| unreachable!("{e:#}"));
        assert_eq!(a.packages(), ["lodash"]);
        assert!(refusal(advisory("pip", None)).contains("about: pip, rubygems"));
        assert!(refusal(advisory("npm", Some("2026-01-01"))).contains("withdrawn at 2026-01-01"));
    }

    #[test]
    fn a_version_that_cannot_be_compared_is_not_called_safe() {
        let a = advisory("npm", None).unwrap_or_else(|e| unreachable!("{e:#}"));
        let mut c = Checked::default();
        let lodash = |version: &str, scope| lockfile::Installed {
            name: "lodash".into(),
            version: version.into(),
            scope,
        };
        let all = [
            lodash("4.17.20", Scope::Dev),
            lodash("4.17.20", Scope::Runtime),
            lodash("4.17.21", Scope::Runtime),
            lodash("git+ssh://git@example.org/lodash.git", Scope::Runtime),
        ];
        c.installs("yarn.lock", &all, &a);
        let uses: Vec<_> = c
            .uses
            .iter()
            .map(|(p, u)| (p.version.as_deref(), u.scope))
            .collect();
        assert_eq!(uses, [(Some("4.17.20"), Scope::Runtime)]);
        assert_eq!(c.unread.len(), 1);
        assert!(c.unread.iter().all(|w| w.contains("cannot be compared")));
    }
}
