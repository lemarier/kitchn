//! kitchn's own skill (`skills/kitchn-rex`: SKILL.md and the Rex scripts),
//! built into the binary and installed by `kitchn setup`.
//!
//! The files go into kitchn's home as a snapshot named after the version and
//! the files' contents (`skill/0.2.0-<hash>`). A snapshot is written to a
//! temporary folder, read back and compared, renamed into place, and only
//! then does the `skill/current` link move to it, in one rename. A failed
//! install leaves the last verified snapshot current. The agents' skill
//! folders (`~/.claude/skills/kitchn-rex`, Codex's) link to `skill/current`,
//! and Rex's init.lua loads the palette from it, so an update never needs
//! another link.

use std::fs;
use std::io;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::launch::with_kitchn_self;

/// The version the embedded files belong to.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The skill's folder name in the agents' skill folders.
pub const NAME: &str = "kitchn-rex";

/// The skill's files, by their path inside the skill, with their bytes.
const FILES: &[(&str, &[u8])] = &[
    (
        "SKILL.md",
        include_bytes!("../../../skills/kitchn-rex/SKILL.md"),
    ),
    (
        "rex/kitchn.lua",
        include_bytes!("../../../skills/kitchn-rex/rex/kitchn.lua"),
    ),
    (
        "rex/watch.lua",
        include_bytes!("../../../skills/kitchn-rex/rex/watch.lua"),
    ),
];

/// The link to the current snapshot, inside the skill root.
const CURRENT: &str = "current";

/// The file in every snapshot that marks it as kitchn's, holding the
/// snapshot's name. Only a folder with it is ever pruned, linked or
/// replaced: a name alone proves nothing.
const MARKER: &str = ".kitchn-snapshot";

/// The skill as this binary installs it: its files, the Lua scripts set to
/// call `exe`, and the snapshot name those contents get.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    name: String,
    files: Vec<(&'static str, Vec<u8>)>,
}

impl Snapshot {
    /// The embedded files, with each Lua script calling `exe`.
    #[must_use]
    pub fn for_exe(exe: &str) -> Self {
        let files: Vec<(&'static str, Vec<u8>)> = FILES
            .iter()
            .map(|(path, bytes)| {
                let lua = Path::new(path).extension().is_some_and(|e| e == "lua");
                let bytes = match (lua, std::str::from_utf8(bytes)) {
                    (true, Ok(text)) => with_kitchn_self(text, exe).into_bytes(),
                    (true | false, _) => bytes.to_vec(),
                };
                (*path, bytes)
            })
            .collect();
        let hash = files.iter().fold(FNV_OFFSET, |h, (path, bytes)| {
            fnv(fnv(fnv(h, path.as_bytes()), &[0]), bytes)
        });
        let name = format!("{VERSION}-{hash:016x}");
        // The marker first: a folder cut short with it is known as kitchn's.
        let files = std::iter::once((MARKER, format!("{name}\n").into_bytes()))
            .chain(files)
            .collect();
        Self { name, files }
    }

    /// The snapshot's folder name: `<version>-<hash of its files>`.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }
}

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;

/// 64-bit FNV-1a, stable across builds (unlike std's hasher), so the same
/// files always get the same snapshot name.
fn fnv(mut h: u64, bytes: &[u8]) -> u64 {
    for b in bytes {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// The version part of a snapshot name (`0.2.0` of `0.2.0-<hash>`).
fn version_of(name: &str) -> &str {
    name.rsplit_once('-').map_or(name, |(v, _)| v)
}

/// Where the skill lives under kitchn's home.
#[must_use]
pub fn root(home: &kitchn_core::Home) -> PathBuf {
    home.root().join("skill")
}

/// The palette script in the current snapshot, as Rex's init.lua loads it.
#[must_use]
pub fn palette_path(root: &Path) -> PathBuf {
    root.join(CURRENT).join("rex").join("kitchn.lua")
}

/// Whether `dir` holds exactly the snapshot's files, byte for byte.
fn verified(dir: &Path, snap: &Snapshot) -> bool {
    let mut found = Vec::new();
    if list_files(dir, Path::new(""), &mut found).is_err() {
        return false;
    }
    found.sort();
    let mut want: Vec<PathBuf> = snap.files.iter().map(|(p, _)| PathBuf::from(p)).collect();
    want.sort();
    found == want
        && snap
            .files
            .iter()
            .all(|(path, bytes)| fs::read(dir.join(path)).is_ok_and(|b| b == *bytes))
}

/// Every file under `dir`, relative to it. A link or anything else that is
/// not a plain file or folder fails: a snapshot holds only kitchn's files.
fn list_files(dir: &Path, rel: &Path, out: &mut Vec<PathBuf>) -> io::Result<()> {
    for entry in fs::read_dir(dir.join(rel))? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let path = rel.join(entry.file_name());
        if kind.is_dir() {
            list_files(dir, &path, out)?;
        } else if kind.is_file() {
            out.push(path);
        } else {
            return Err(io::Error::other("not a plain file"));
        }
    }
    Ok(())
}

/// What [`install`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub enum Installed {
    /// The current snapshot already held these files.
    Current,
    /// `current` moved to this binary's snapshot, from `was` when there was one.
    Switched {
        /// The snapshot current before, if any.
        was: Option<String>,
    },
}

/// The snapshot name a kitchn snapshot folder `root/dir` holds in its
/// marker; `None` for anything else (a link, a file, a folder without it).
fn owned(root: &Path, dir: &str) -> Option<String> {
    if dir.is_empty() || dir.contains('/') || dir == "." || dir == ".." {
        return None;
    }
    let path = root.join(dir);
    if !fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir()) {
        return None;
    }
    let text = fs::read_to_string(path.join(MARKER)).ok()?;
    let name = text.trim_end_matches('\n');
    is_snapshot_name(name).then(|| name.to_owned())
}

/// What is at `root/current`.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Current {
    /// Nothing yet.
    None,
    /// kitchn's link to one of its snapshots: the folder, and the name its
    /// marker holds.
    Ours { dir: String, name: String },
    /// Something kitchn did not make, described.
    Foreign(String),
}

fn current(root: &Path) -> Current {
    let path = root.join(CURRENT);
    let Ok(meta) = fs::symlink_metadata(&path) else {
        return Current::None;
    };
    if !meta.file_type().is_symlink() {
        return Current::Foreign(if meta.is_dir() { "a folder" } else { "a file" }.into());
    }
    let Ok(target) = fs::read_link(&path) else {
        return Current::Foreign("a link kitchn cannot read".into());
    };
    let dir = target.to_str().unwrap_or_default();
    match owned(root, dir) {
        Some(name) => Current::Ours {
            dir: dir.to_owned(),
            name,
        },
        None => Current::Foreign(format!("a link to {}", target.display())),
    }
}

/// Installs `snap` under `root` and makes it current: written to a
/// temporary folder, checked, renamed into a folder of its own, then
/// `current` moved in one rename. Nothing is removed before that: on any
/// failure `current` still names the snapshot it named, whole. A `current`
/// kitchn did not make is refused, never replaced. After the switch, only
/// marked snapshots other than the new and the previous one are removed.
///
/// # Errors
/// When `current` is not kitchn's, a folder or file cannot be written, the
/// written files do not read back as written, or `current` cannot be moved.
pub fn install(root: &Path, snap: &Snapshot) -> Result<Installed> {
    let (was_dir, was) = match current(root) {
        Current::Foreign(what) => bail!(
            "{} is {what}, not kitchn's; move it away and run kitchn setup again",
            root.join(CURRENT).display()
        ),
        Current::None => (None, None),
        Current::Ours { dir, name } => {
            if verified(&root.join(&dir), snap) {
                return Ok(Installed::Current);
            }
            (Some(dir), Some(name))
        }
    };
    kitchn_core::private::create_dir_all(root)
        .with_context(|| format!("creating {}", root.display()))?;
    let dir = if verified(&root.join(&snap.name), snap) {
        snap.name.clone()
    } else {
        // A same-named entry that does not verify (edited, cut short, or
        // not kitchn's) stays as it is: this one gets a folder of its own.
        let dir = if fs::symlink_metadata(root.join(&snap.name)).is_err() {
            snap.name.clone()
        } else {
            format!("{}.{}", snap.name, uuid::Uuid::new_v4().simple())
        };
        let tmp = root.join(format!(".tmp-{}-{}", snap.name, uuid::Uuid::new_v4()));
        let placed = write_snapshot(&tmp, snap).and_then(|()| {
            fs::rename(&tmp, root.join(&dir))
                .with_context(|| format!("renaming into {}", root.join(&dir).display()))
        });
        if let Err(e) = placed {
            // Best effort: a marked .tmp folder is removed by the next install.
            let _ = fs::remove_dir_all(&tmp);
            return Err(e);
        }
        dir
    };
    let link = root.join(format!(".{CURRENT}-{}", uuid::Uuid::new_v4()));
    symlink(&dir, &link).with_context(|| format!("linking {}", link.display()))?;
    if let Err(e) = fs::rename(&link, root.join(CURRENT)) {
        let _ = fs::remove_file(&link);
        return Err(e).with_context(|| format!("moving {}", root.join(CURRENT).display()));
    }
    prune(root, &dir, was_dir.as_deref());
    Ok(Installed::Switched { was })
}

/// Writes `snap`'s files into the new folder `dir` and checks them.
fn write_snapshot(dir: &Path, snap: &Snapshot) -> Result<()> {
    kitchn_core::private::create_dir(dir).with_context(|| format!("creating {}", dir.display()))?;
    for (rel, bytes) in &snap.files {
        let path = dir.join(rel);
        if let Some(parent) = path.parent() {
            kitchn_core::private::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }
        kitchn_core::private::write(&path, bytes)
            .with_context(|| format!("writing {}", path.display()))?;
    }
    if !verified(dir, snap) {
        bail!("{} does not read back as written", dir.display());
    }
    Ok(())
}

/// Removes kitchn's snapshots other than `keep` and `previous`, its
/// temporary folders and links left by an interrupted install. Ownership is
/// checked on each entry (the marker, or a link to a marked snapshot); a
/// name alone never removes anything, and a failure leaves the entry.
fn prune(root: &Path, keep: &str, previous: Option<&str>) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if name == CURRENT || name == keep || Some(name.as_str()) == previous {
            continue;
        }
        let path = entry.path();
        if name.starts_with(&format!(".{CURRENT}-")) {
            let ours = fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink())
                && fs::read_link(&path)
                    .ok()
                    .and_then(|t| t.to_str().and_then(|d| owned(root, d)))
                    .is_some();
            if ours {
                let _ = fs::remove_file(&path);
            }
        } else if owned(root, &name).is_some() {
            let _ = fs::remove_dir_all(&path);
        }
    }
}

/// `<version>-<16 hex digits>`, one path component.
fn is_snapshot_name(name: &str) -> bool {
    !name.contains('/')
        && !name.starts_with('.')
        && name.rsplit_once('-').is_some_and(|(v, h)| {
            !v.is_empty() && h.len() == 16 && h.bytes().all(|b| b.is_ascii_hexdigit())
        })
}

/// What the installed skill is, next to this binary's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    /// The current snapshot holds this binary's files.
    Current,
    /// Nothing installed.
    Missing,
    /// Another snapshot is current: an older (or newer) kitchn, or the same
    /// version built elsewhere.
    Other {
        /// The installed snapshot's version.
        version: String,
    },
    /// This binary's snapshot is current, but its files changed since.
    Changed,
    /// `current` is something kitchn did not make (described): left alone.
    Foreign(String),
}

/// The installed skill under `root`, next to `snap`.
#[must_use]
pub fn state(root: &Path, snap: &Snapshot) -> State {
    match current(root) {
        Current::None => State::Missing,
        Current::Foreign(what) => State::Foreign(what),
        Current::Ours { dir, name } if name == snap.name => {
            if verified(&root.join(&dir), snap) {
                State::Current
            } else {
                State::Changed
            }
        }
        Current::Ours { name, .. } => State::Other {
            version: version_of(&name).to_owned(),
        },
    }
}

/// An agent whose skills folder links to kitchn's skill.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Agent {
    /// Claude Code: `$CLAUDE_CONFIG_DIR/skills`, else `~/.claude/skills`.
    Claude,
    /// Codex: `$CODEX_HOME/skills`, else `~/.codex/skills`.
    Codex,
}

impl Agent {
    /// Its name, as setup prints it.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Claude => "Claude",
            Self::Codex => "Codex",
        }
    }
}

/// Where an agent finds kitchn's skill, when the agent is there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    /// Which agent.
    pub agent: Agent,
    /// The link: `<skills folder>/kitchn-rex`.
    pub link: PathBuf,
    /// Whether the agent is installed; a missing one gets no link.
    pub installed: bool,
}

/// The agents' links, from the environment: Claude Code's skills folder
/// always, Codex's when Codex is on `PATH`, named by `KR_CODEX_BIN`, or has
/// its home folder.
#[must_use]
pub fn targets() -> Vec<Target> {
    let home = std::env::var_os("HOME").map_or_else(PathBuf::new, PathBuf::from);
    let dir = |var: &str, default: &str| {
        std::env::var_os(var)
            .filter(|v| !v.is_empty())
            .map_or_else(|| home.join(default), PathBuf::from)
    };
    let codex_home = dir("CODEX_HOME", ".codex");
    let codex = crate::repo::on_path("codex")
        || std::env::var_os("KR_CODEX_BIN").is_some()
        || codex_home.is_dir();
    vec![
        Target {
            agent: Agent::Claude,
            link: dir("CLAUDE_CONFIG_DIR", ".claude")
                .join("skills")
                .join(NAME),
            installed: true,
        },
        Target {
            agent: Agent::Codex,
            link: codex_home.join("skills").join(NAME),
            installed: codex,
        },
    ]
}

/// What is at an agent's skill path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Link {
    /// Kitchn's link to `skill/current`.
    Ours,
    /// A link to one of kitchn's (marked) snapshots instead of `current`.
    Stale,
    /// Nothing.
    Missing,
    /// Something kitchn did not make: never changed.
    Foreign(String),
}

/// The link's target as an absolute path, resolving a relative one.
fn link_target(link: &Path) -> Option<PathBuf> {
    let t = fs::read_link(link).ok()?;
    Some(if t.is_absolute() {
        t
    } else {
        link.parent().map_or(t.clone(), |p| p.join(&t))
    })
}

/// `path` with its folder resolved (redirected homes compare equal), the
/// last part kept as written.
fn resolved(path: &Path) -> PathBuf {
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => {
            fs::canonicalize(parent).map_or_else(|_| path.to_path_buf(), |p| p.join(name))
        }
        (None | Some(_), _) => path.to_path_buf(),
    }
}

/// What is at `link`, next to the skill under `root`.
#[must_use]
pub fn link_state(link: &Path, root: &Path) -> Link {
    let Ok(meta) = fs::symlink_metadata(link) else {
        return Link::Missing;
    };
    if !meta.file_type().is_symlink() {
        let what = if meta.is_dir() { "a folder" } else { "a file" };
        return Link::Foreign(format!("{what} of your own"));
    }
    let Some(target) = link_target(link) else {
        return Link::Foreign("a link kitchn cannot read".into());
    };
    let (target, root) = (resolved(&target), resolved(root));
    if target == root.join(CURRENT) {
        Link::Ours
    } else if target.parent() == Some(root.as_path())
        && target
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| owned(&root, n))
            .is_some()
    {
        Link::Stale
    } else {
        Link::Foreign(format!("a link to {}", target.display()))
    }
}

/// What [`link`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub enum Linked {
    /// It was kitchn's link already.
    Already,
    /// Made, or moved from an old snapshot to `current`.
    Made,
    /// Something else is there; nothing changed.
    Refused(String),
}

/// Makes `link` kitchn's link to `root/current`. Kitchn's own link is
/// updated; anything else is left as it is and described. A redirected
/// skills folder (a linked `~/.claude`) is followed.
///
/// # Errors
/// When the skills folder or the link cannot be written.
pub fn link(link: &Path, root: &Path) -> Result<Linked> {
    let want = root.join(CURRENT);
    match link_state(link, root) {
        Link::Ours => Ok(Linked::Already),
        Link::Foreign(what) => Ok(Linked::Refused(what)),
        Link::Missing => {
            if let Some(dir) = link.parent() {
                fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
            }
            symlink(&want, link).with_context(|| format!("linking {}", link.display()))?;
            Ok(Linked::Made)
        }
        Link::Stale => {
            let name = link.file_name().map(|n| n.to_string_lossy().into_owned());
            let tmp = link.with_file_name(format!(
                ".{}-{}",
                name.as_deref().unwrap_or(NAME),
                uuid::Uuid::new_v4()
            ));
            symlink(&want, &tmp).with_context(|| format!("linking {}", tmp.display()))?;
            if let Err(e) = fs::rename(&tmp, link) {
                let _ = fs::remove_file(&tmp);
                return Err(e).with_context(|| format!("moving {}", link.display()));
            }
            Ok(Linked::Made)
        }
    }
}

/// How to clear `link` when something else is there.
#[must_use]
pub fn resolve_hint(link: &Path, what: &str) -> String {
    format!(
        "{} is {what}; kitchn leaves it alone. To use kitchn's skill, move it away \
         (mv {0} {0}.mine) and run kitchn setup again",
        link.display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp() -> tempfile::TempDir {
        tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"))
    }

    fn ok<T>(r: Result<T>) -> T {
        r.unwrap_or_else(|e| unreachable!("{e:#}"))
    }

    /// The repository's skill folder, file by file.
    fn skill_dir_files() -> Vec<PathBuf> {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/kitchn-rex");
        let mut out = Vec::new();
        list_files(&dir, Path::new(""), &mut out).unwrap_or_else(|e| unreachable!("{e}"));
        out.sort();
        out
    }

    #[test]
    fn every_file_of_the_skill_is_built_in() {
        let mut built: Vec<PathBuf> = FILES.iter().map(|(p, _)| PathBuf::from(p)).collect();
        built.sort();
        assert_eq!(built, skill_dir_files(), "add the new file to FILES");
    }

    #[test]
    fn lua_scripts_call_the_binary_and_the_name_follows_the_contents() {
        let a = Snapshot::for_exe("/a/kitchn");
        let lua = a.files.iter().find(|(p, _)| *p == "rex/kitchn.lua");
        assert!(lua.is_some_and(|(_, b)| b.starts_with(b"local KITCHN_SELF = \"/a/kitchn\"\n")));
        let md = a.files.iter().find(|(p, _)| *p == "SKILL.md");
        assert!(md.is_some_and(|(_, b)| !b.starts_with(b"local")));
        assert_eq!(a, Snapshot::for_exe("/a/kitchn"));
        assert_ne!(a.name(), Snapshot::for_exe("/b/kitchn").name());
        assert!(a.name().starts_with(&format!("{VERSION}-")));
        assert!(is_snapshot_name(a.name()));
        assert_eq!(version_of(a.name()), VERSION);
        assert_eq!(version_of("0.3.0-beta.1-0123456789abcdef"), "0.3.0-beta.1");
        assert!(!is_snapshot_name("current") && !is_snapshot_name("notes-x"));
    }

    #[test]
    fn a_fresh_install_writes_a_verified_snapshot_and_points_current_at_it() {
        let t = tmp();
        let root = t.path().join("skill");
        let snap = Snapshot::for_exe("/a/kitchn");
        assert_eq!(state(&root, &snap), State::Missing);
        assert_eq!(ok(install(&root, &snap)), Installed::Switched { was: None });
        assert_eq!(state(&root, &snap), State::Current);
        assert_eq!(
            fs::read_link(root.join(CURRENT)).ok(),
            Some(PathBuf::from(snap.name()))
        );
        assert!(palette_path(&root).is_file());
        assert_eq!(
            ok(install(&root, &snap)),
            Installed::Current,
            "twice is a no-op"
        );
        let names: Vec<String> = fs::read_dir(&root)
            .map(|d| {
                d.flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        assert_eq!(names.len(), 2, "the snapshot and current only: {names:?}");
    }

    #[test]
    fn an_update_switches_current_and_keeps_only_the_previous_snapshot() {
        let t = tmp();
        let root = t.path().join("skill");
        let (one, two, three) = (
            Snapshot::for_exe("/1/kitchn"),
            Snapshot::for_exe("/2/kitchn"),
            Snapshot::for_exe("/3/kitchn"),
        );
        let _ = ok(install(&root, &one));
        assert_eq!(
            ok(install(&root, &two)),
            Installed::Switched {
                was: Some(one.name().to_owned())
            }
        );
        assert_eq!(
            state(&root, &one),
            State::Other {
                version: VERSION.into()
            }
        );
        assert_eq!(state(&root, &two), State::Current);
        let _ = ok(install(&root, &three));
        assert!(
            !root.join(one.name()).exists(),
            "older than previous: removed"
        );
        assert!(root.join(two.name()).is_dir(), "the previous one stays");
        assert_eq!(state(&root, &three), State::Current);
    }

    #[test]
    fn an_edited_snapshot_is_reported_and_rewritten() {
        let t = tmp();
        let root = t.path().join("skill");
        let snap = Snapshot::for_exe("/a/kitchn");
        let _ = ok(install(&root, &snap));
        let edited = root.join(snap.name()).join("SKILL.md");
        ok(fs::write(&edited, "mine").map_err(anyhow::Error::from));
        assert_eq!(state(&root, &snap), State::Changed);
        let _ = ok(install(&root, &snap));
        assert_eq!(state(&root, &snap), State::Current);
    }

    #[test]
    fn a_failed_write_keeps_the_last_verified_snapshot() {
        use std::os::unix::fs::PermissionsExt;
        let t = tmp();
        let root = t.path().join("skill");
        let old = Snapshot::for_exe("/old/kitchn");
        let _ = ok(install(&root, &old));
        // A read-only root: the new snapshot's folder cannot be created.
        ok(
            fs::set_permissions(&root, fs::Permissions::from_mode(0o500))
                .map_err(anyhow::Error::from),
        );
        let new = Snapshot::for_exe("/new/kitchn");
        let failed = install(&root, &new);
        ok(
            fs::set_permissions(&root, fs::Permissions::from_mode(0o700))
                .map_err(anyhow::Error::from),
        );
        assert!(failed.is_err());
        assert_eq!(state(&root, &old), State::Current, "old one still current");
        assert!(!root.join(new.name()).exists());
        assert_eq!(
            ok(install(&root, &new)),
            Installed::Switched {
                was: Some(old.name().to_owned())
            },
            "the next try installs it"
        );
    }

    #[test]
    fn a_real_current_folder_is_not_replaced() {
        let t = tmp();
        let root = t.path().join("skill");
        ok(fs::create_dir_all(root.join(CURRENT).join("x")).map_err(anyhow::Error::from));
        assert!(install(&root, &Snapshot::for_exe("/a/kitchn")).is_err());
        assert!(root.join(CURRENT).join("x").is_dir());
    }

    #[test]
    fn a_missing_link_is_made_and_an_old_snapshot_link_moves_to_current() {
        let t = tmp();
        let root = t.path().join("home/skill");
        let snap = Snapshot::for_exe("/a/kitchn");
        let _ = ok(install(&root, &snap));
        let link_path = t.path().join(".claude/skills").join(NAME);
        assert_eq!(link_state(&link_path, &root), Link::Missing);
        assert_eq!(ok(link(&link_path, &root)), Linked::Made);
        assert_eq!(link_state(&link_path, &root), Link::Ours);
        assert!(link_path.join("SKILL.md").is_file());
        assert_eq!(ok(link(&link_path, &root)), Linked::Already);

        ok(fs::remove_file(&link_path).map_err(anyhow::Error::from));
        ok(symlink(root.join(snap.name()), &link_path).map_err(anyhow::Error::from));
        assert_eq!(link_state(&link_path, &root), Link::Stale);
        assert_eq!(ok(link(&link_path, &root)), Linked::Made);
        assert_eq!(link_state(&link_path, &root), Link::Ours);
    }

    #[test]
    fn a_foreign_folder_or_link_is_left_alone() {
        let t = tmp();
        let root = t.path().join("home/skill");
        let _ = ok(install(&root, &Snapshot::for_exe("/a/kitchn")));
        let skills = t.path().join(".claude/skills");
        let own = skills.join(NAME);
        ok(fs::create_dir_all(&own).map_err(anyhow::Error::from));
        ok(fs::write(own.join("SKILL.md"), "the owner's").map_err(anyhow::Error::from));
        assert_eq!(
            ok(link(&own, &root)),
            Linked::Refused("a folder of your own".into())
        );
        assert_eq!(
            fs::read_to_string(own.join("SKILL.md")).ok().as_deref(),
            Some("the owner's")
        );

        let clone = t.path().join("src/kitchn/skills/kitchn-rex");
        ok(fs::create_dir_all(&clone).map_err(anyhow::Error::from));
        let elsewhere = t.path().join(".codex/skills").join(NAME);
        ok(fs::create_dir_all(t.path().join(".codex/skills")).map_err(anyhow::Error::from));
        ok(symlink(&clone, &elsewhere).map_err(anyhow::Error::from));
        let Linked::Refused(what) = ok(link(&elsewhere, &root)) else {
            unreachable!("a link elsewhere is not kitchn's")
        };
        assert!(what.starts_with("a link to ") && what.ends_with("src/kitchn/skills/kitchn-rex"));
        assert_eq!(fs::read_link(&elsewhere).ok(), Some(clone));
        assert!(resolve_hint(&elsewhere, &what).contains("kitchn setup again"));
    }

    #[test]
    fn a_link_into_the_skill_root_that_is_no_snapshot_is_foreign() {
        let t = tmp();
        let root = t.path().join("home/skill");
        let _ = ok(install(&root, &Snapshot::for_exe("/a/kitchn")));
        let mine = root.join("my-skill");
        ok(fs::create_dir_all(&mine).map_err(anyhow::Error::from));
        let link_path = t.path().join("skills").join(NAME);
        ok(fs::create_dir_all(t.path().join("skills")).map_err(anyhow::Error::from));
        ok(symlink(&mine, &link_path).map_err(anyhow::Error::from));
        assert!(matches!(link(&link_path, &root), Ok(Linked::Refused(_))));
        assert_eq!(fs::read_link(&link_path).ok(), Some(mine));
    }

    #[test]
    fn a_current_kitchn_did_not_make_is_refused_and_left_alone() {
        let t = tmp();
        let root = t.path().join("skill");
        let snap = Snapshot::for_exe("/a/kitchn");
        let _ = ok(install(&root, &snap));
        // A link elsewhere, even to a folder with the right name.
        let elsewhere = t.path().join("other").join(snap.name());
        ok(fs::create_dir_all(&elsewhere).map_err(anyhow::Error::from));
        ok(fs::remove_file(root.join(CURRENT)).map_err(anyhow::Error::from));
        ok(symlink(&elsewhere, root.join(CURRENT)).map_err(anyhow::Error::from));
        assert!(matches!(state(&root, &snap), State::Foreign(w) if w.starts_with("a link to ")));
        let refused = install(&root, &snap);
        assert!(refused.is_err_and(|e| e.to_string().contains("not kitchn's")));
        assert_eq!(fs::read_link(root.join(CURRENT)).ok(), Some(elsewhere));
        // A link to an unmarked folder beside it is not kitchn's either.
        let unmarked = "0.1.0-0123456789abcdef";
        ok(fs::create_dir_all(root.join(unmarked)).map_err(anyhow::Error::from));
        ok(fs::remove_file(root.join(CURRENT)).map_err(anyhow::Error::from));
        ok(symlink(unmarked, root.join(CURRENT)).map_err(anyhow::Error::from));
        assert!(matches!(state(&root, &snap), State::Foreign(_)));
        assert!(install(&root, &snap).is_err());
        assert!(root.join(unmarked).is_dir());
    }

    #[test]
    fn a_folder_that_only_looks_like_a_snapshot_is_never_pruned() {
        let t = tmp();
        let root = t.path().join("skill");
        let _ = ok(install(&root, &Snapshot::for_exe("/1/kitchn")));
        let notes = root.join("notes-0123456789abcdef");
        ok(fs::create_dir_all(&notes).map_err(anyhow::Error::from));
        ok(fs::write(notes.join("mine.md"), "keep").map_err(anyhow::Error::from));
        let stray = root.join(".tmp-mine");
        ok(fs::create_dir_all(&stray).map_err(anyhow::Error::from));
        for exe in ["/2/kitchn", "/3/kitchn", "/4/kitchn"] {
            let _ = ok(install(&root, &Snapshot::for_exe(exe)));
        }
        assert_eq!(
            fs::read_to_string(notes.join("mine.md")).ok().as_deref(),
            Some("keep")
        );
        assert!(stray.is_dir(), "an unmarked .tmp folder is not kitchn's");
        let marked = fs::read_dir(&root)
            .map(|d| {
                d.flatten()
                    .filter(|e| {
                        e.file_name()
                            .to_str()
                            .and_then(|n| owned(&root, n))
                            .is_some()
                    })
                    .count()
            })
            .unwrap_or_default();
        assert_eq!(marked, 2, "the current and previous snapshots");
    }

    #[test]
    fn a_failed_repair_keeps_the_edited_snapshot_current_and_whole() {
        use std::os::unix::fs::PermissionsExt;
        let t = tmp();
        let root = t.path().join("skill");
        let snap = Snapshot::for_exe("/a/kitchn");
        let _ = ok(install(&root, &snap));
        let edited = root.join(snap.name()).join("SKILL.md");
        ok(fs::write(&edited, "mine").map_err(anyhow::Error::from));
        ok(
            fs::set_permissions(&root, fs::Permissions::from_mode(0o500))
                .map_err(anyhow::Error::from),
        );
        let failed = install(&root, &snap);
        ok(
            fs::set_permissions(&root, fs::Permissions::from_mode(0o700))
                .map_err(anyhow::Error::from),
        );
        assert!(failed.is_err());
        assert_eq!(
            state(&root, &snap),
            State::Changed,
            "still current, not dangling"
        );
        assert_eq!(fs::read_to_string(&edited).ok().as_deref(), Some("mine"));
        let _ = ok(install(&root, &snap));
        assert_eq!(state(&root, &snap), State::Current);
        assert!(
            fs::read_link(root.join(CURRENT)).is_ok_and(|d| d != Path::new(snap.name())),
            "the repair is a folder of its own"
        );
    }

    #[test]
    fn a_link_to_a_folder_that_only_looks_like_a_snapshot_is_foreign() {
        let t = tmp();
        let root = t.path().join("home/skill");
        let _ = ok(install(&root, &Snapshot::for_exe("/a/kitchn")));
        let notes = root.join("notes-0123456789abcdef");
        ok(fs::create_dir_all(&notes).map_err(anyhow::Error::from));
        let link_path = t.path().join("skills").join(NAME);
        ok(fs::create_dir_all(t.path().join("skills")).map_err(anyhow::Error::from));
        ok(symlink(&notes, &link_path).map_err(anyhow::Error::from));
        assert!(matches!(link(&link_path, &root), Ok(Linked::Refused(_))));
        assert_eq!(fs::read_link(&link_path).ok(), Some(notes));
    }

    #[test]
    fn a_redirected_claude_folder_is_followed() {
        let t = tmp();
        let root = t.path().join("home/skill");
        let _ = ok(install(&root, &Snapshot::for_exe("/a/kitchn")));
        let dotfiles = t.path().join("dotfiles/claude");
        ok(fs::create_dir_all(&dotfiles).map_err(anyhow::Error::from));
        ok(symlink(&dotfiles, t.path().join(".claude")).map_err(anyhow::Error::from));
        let link_path = t.path().join(".claude/skills").join(NAME);
        assert_eq!(ok(link(&link_path, &root)), Linked::Made);
        assert!(
            fs::symlink_metadata(dotfiles.join("skills").join(NAME))
                .is_ok_and(|m| m.file_type().is_symlink()),
            "the link lives in the redirected folder"
        );
        assert!(
            fs::symlink_metadata(t.path().join(".claude"))
                .is_ok_and(|m| m.file_type().is_symlink()),
            "the redirect itself stays"
        );
        assert_eq!(link_state(&link_path, &root), Link::Ours);
    }

    #[test]
    fn a_redirected_kitchn_home_still_counts_as_kitchns() {
        let t = tmp();
        let real = t.path().join("data/kitchn");
        ok(fs::create_dir_all(&real).map_err(anyhow::Error::from));
        ok(symlink(&real, t.path().join(".kitchn-rex")).map_err(anyhow::Error::from));
        let via_link = t.path().join(".kitchn-rex/skill");
        let _ = ok(install(&via_link, &Snapshot::for_exe("/a/kitchn")));
        let link_path = t.path().join("skills").join(NAME);
        ok(fs::create_dir_all(t.path().join("skills")).map_err(anyhow::Error::from));
        ok(symlink(real.join("skill/current"), &link_path).map_err(anyhow::Error::from));
        assert_eq!(link_state(&link_path, &via_link), Link::Ours);
    }
}
