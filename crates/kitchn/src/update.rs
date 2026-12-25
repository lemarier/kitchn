//! `kitchn update`: replaces this binary with the latest GitHub release's.
//!
//! It reads the release the way `install.sh` does: `SHA256SUMS` names one
//! archive per target, `kitchn-<version>-<target>.tar.gz`, so the latest
//! version needs no API call. The archive is checked against its sum, the
//! binary in it is copied next to the installed one, run once for its
//! version, and renamed over it: on any failure the installed one is as it
//! was. The new kitchn then restarts the boards and the watcher that still
//! run the old one ([`crate::keepalive::ensure_all`]).

use std::fmt;
use std::fs;
use std::io::{Read as _, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::str::FromStr;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use kitchn_core::Home;
use sha2::{Digest as _, Sha256};

use crate::bounded::Ended;
use crate::changes::{Version, build_version};

/// Where kitchn's releases are.
const RELEASES: &str = "https://github.com/lemarier/kitchn/releases";
/// Names another folder holding the release's files, as for `install.sh`.
const RELEASE_URL: &str = "KITCHN_RELEASE_URL";
/// The file with each archive's checksum.
const SUMS: &str = "SHA256SUMS";
/// The most read of [`SUMS`]: a line per archive.
const SUMS_MAX: u64 = 64 * 1024;
/// The most an archive may weigh (one is about 6 MB).
const ARCHIVE_MAX: u64 = 200 * 1024 * 1024;
/// How long [`SUMS`], and any local step, may take.
const SHORT: Duration = Duration::from_secs(60);
/// How long the archive may take.
const LONG: Duration = Duration::from_secs(600);
/// How a kitchn built from source is updated.
const FROM_SOURCE: &str = "pull its checkout and run just install there";

/// A Mac kitchn is released for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Target {
    AppleSilicon,
    Intel,
}

impl fmt::Display for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::AppleSilicon => "aarch64-apple-darwin",
            Self::Intel => "x86_64-apple-darwin",
        })
    }
}

impl Target {
    /// This machine's, by its processor and not by this binary's: an Intel
    /// kitchn running under Rosetta is replaced by the Apple Silicon one.
    fn of_this_machine() -> Result<Self> {
        let system = said("uname", &["-s"])?;
        // Not every Mac knows this name: then the processor decides.
        let arm = said("sysctl", &["-n", "hw.optional.arm64"]).is_ok_and(|v| v == "1");
        Self::from_machine(&system, arm, &said("uname", &["-m"])?)
    }

    /// From `uname -s`, whether `hw.optional.arm64` is 1, and `uname -m`.
    fn from_machine(system: &str, arm: bool, processor: &str) -> Result<Self> {
        match (system, arm, processor) {
            ("Darwin", true, _) | ("Darwin", false, "arm64") => Ok(Self::AppleSilicon),
            ("Darwin", false, "x86_64") => Ok(Self::Intel),
            ("Darwin", false, other) => bail!("kitchn has no release for the processor {other}"),
            (other, _, _) => bail!(
                "kitchn is released for macOS only, not {other}: build it from source ({FROM_SOURCE})"
            ),
        }
    }
}

/// What `program args` printed, trimmed.
fn said(program: &str, args: &[&str]) -> Result<String> {
    let out = kitchn_core::child::output(Command::new(program).args(args), SHORT)
        .with_context(|| format!("running {program}"))?;
    if !out.status.success() {
        bail!("{program} {} failed ({})", args.join(" "), out.status);
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// A file's SHA-256.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Checksum([u8; 32]);

impl Checksum {
    /// The sum of the file at `path`.
    fn of(path: &Path) -> Result<Self> {
        let read = || format!("reading {}", path.display());
        let mut file = fs::File::open(path).with_context(read)?;
        let mut sum = Sha256::new();
        let mut buffer = vec![0; 64 * 1024];
        loop {
            let n = file.read(&mut buffer).with_context(read)?;
            if n == 0 {
                return Ok(Self(sum.finalize().into()));
            }
            sum.update(buffer.get(..n).unwrap_or_default());
        }
    }
}

impl FromStr for Checksum {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        let bad = || anyhow!("{s:?} is not a SHA-256 checksum");
        if s.len() != 64 || !s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            return Err(bad());
        }
        let mut sum = [0; 32];
        for (i, byte) in sum.iter_mut().enumerate() {
            let pair = s.get(i * 2..i * 2 + 2).ok_or_else(bad)?;
            *byte = u8::from_str_radix(pair, 16).map_err(|_| bad())?;
        }
        Ok(Self(sum))
    }
}

impl fmt::Display for Checksum {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|b| write!(f, "{b:02x}"))
    }
}

/// One archive of a release.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Asset {
    version: Version,
    target: Target,
    checksum: Checksum,
}

impl Asset {
    /// The archive for `target` in a release's `SHA256SUMS`, whose lines are
    /// `<sha256>  kitchn-<version>-<target>.tar.gz`.
    ///
    /// # Errors
    /// When it lists none or several for `target`, or names no version or
    /// checksum.
    fn find(sums: &str, target: Target) -> Result<Self> {
        let end = format!("-{target}.tar.gz");
        let mut found = sums.lines().filter_map(|line| {
            let mut words = line.split_whitespace();
            let (sum, name) = (words.next()?, words.next()?);
            let version = name.strip_prefix("kitchn-")?.strip_suffix(end.as_str())?;
            Some((sum, version))
        });
        let (sum, version) = found
            .next()
            .with_context(|| format!("the release has no archive for {target}"))?;
        if found.next().is_some() {
            bail!("the release lists more than one archive for {target}");
        }
        Ok(Self {
            version: version.parse()?,
            target,
            checksum: sum.parse()?,
        })
    }

    /// The folder in the archive, which its name comes from.
    fn folder(&self) -> String {
        format!("kitchn-{}-{}", self.version, self.target)
    }

    fn file(&self) -> String {
        format!("{}.tar.gz", self.folder())
    }
}

/// Where a release's files are read from.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Source {
    /// kitchn's releases on GitHub.
    GitHub,
    /// The folder [`RELEASE_URL`] names.
    Folder(String),
}

impl Source {
    fn new(url: Option<String>) -> Result<Self> {
        match url.filter(|u| !u.is_empty()) {
            None => Ok(Self::GitHub),
            Some(u) if u.starts_with("https://") || u.starts_with("file://") => {
                Ok(Self::Folder(u.trim_end_matches('/').to_owned()))
            }
            Some(u) => bail!("{RELEASE_URL} must start with https:// or file://, not {u:?}"),
        }
    }

    /// The latest release's [`SUMS`].
    fn sums(&self) -> String {
        match self {
            Self::GitHub => format!("{RELEASES}/latest/download/{SUMS}"),
            Self::Folder(url) => format!("{url}/{SUMS}"),
        }
    }

    /// `asset`'s archive: of its own version, not of the latest, which may
    /// be another by now.
    fn archive(&self, asset: &Asset) -> String {
        match self {
            Self::GitHub => format!("{RELEASES}/download/v{}/{}", asset.version, asset.file()),
            Self::Folder(url) => format!("{url}/{}", asset.file()),
        }
    }
}

/// Downloads `url` to `to`: at most `max` bytes, within `limit`.
fn download(url: &str, to: &Path, max: u64, limit: Duration) -> Result<()> {
    let out = kitchn_core::child::output(
        Command::new("curl")
            .args(["-fsSL", "--proto", "=https,file", "--proto-redir", "=https"])
            .args(["--connect-timeout", "20", "--max-filesize"])
            .arg(max.to_string())
            .arg("-o")
            .arg(to)
            .arg(url),
        limit,
    )
    .with_context(|| format!("downloading {url} with curl"))?;
    if !out.status.success() {
        bail!(
            "could not download {url}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

/// How the installed kitchn compares with the latest release.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Standing {
    /// The release is newer.
    Behind,
    /// They are the same version.
    Current,
    /// The release is older.
    Ahead,
}

impl Standing {
    fn of(installed: Version, latest: Version) -> Self {
        match installed.cmp(&latest) {
            std::cmp::Ordering::Less => Self::Behind,
            std::cmp::Ordering::Equal => Self::Current,
            std::cmp::Ordering::Greater => Self::Ahead,
        }
    }
}

/// Where the installed binary came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Origin {
    /// A release's binary, which an update may replace.
    Release,
    /// Built from a checkout: `just install`, `cargo install`, `cargo build`.
    Source,
}

impl Origin {
    /// Of this binary, by what it was built with, wherever it is installed.
    fn current() -> Self {
        let mut built = option_env!("KITCHN_BUILD").map(str::to_owned);
        // The end-to-end tests run a debug build as either kind.
        if cfg!(debug_assertions) && built.is_none() {
            built = std::env::var("KITCHN_BUILD").ok();
        }
        Self::of(built.as_deref())
    }

    /// Of a binary built with `KITCHN_BUILD` set to `built`: only the
    /// release workflow sets it, to `release`.
    fn of(built: Option<&str>) -> Self {
        match built {
            Some("release") => Self::Release,
            Some(_) | None => Self::Source,
        }
    }
}

/// `kitchn update [--check]`.
///
/// # Errors
/// When the latest release cannot be read, this kitchn was built from source
/// and the release is newer, a worker asks, or the new binary cannot be
/// checked or put in place; also when it is in place and the boards or the
/// watcher could not be restarted, which it says.
pub fn run(check: bool) -> Result<()> {
    // Links resolved: the file itself is replaced, not a link to it.
    let exe = std::env::current_exe()
        .and_then(fs::canonicalize)
        .context("finding the installed kitchn")?;
    if !check {
        crate::caller::require_lead(&Home::from_env()?, "kitchn update")?;
    }
    let source = Source::new(std::env::var(RELEASE_URL).ok())?;
    let target = Target::of_this_machine()?;
    let dir = tempfile::Builder::new()
        .prefix("kitchn-update.")
        .tempdir()
        .context("making a temporary folder")?;
    let sums = dir.path().join(SUMS);
    download(&source.sums(), &sums, SUMS_MAX, SHORT)
        .context("could not read kitchn's latest release")?;
    let asset = Asset::find(
        &fs::read_to_string(&sums).with_context(|| format!("reading {SUMS}"))?,
        target,
    )?;
    let installed = build_version()?;
    let latest = asset.version;
    match Standing::of(installed, latest) {
        Standing::Current => {
            println!("kitchn {installed} is the latest release");
            return Ok(());
        }
        Standing::Ahead => {
            println!("kitchn {installed} is newer than the latest release, {latest}");
            return Ok(());
        }
        Standing::Behind => {}
    }
    match (check, Origin::current()) {
        (true, origin) => {
            let how = match origin {
                Origin::Release => "run kitchn update".to_owned(),
                Origin::Source => format!("this one was built from source: {FROM_SOURCE}"),
            };
            println!("kitchn {latest} is available (this is {installed}); {how}");
            return Ok(());
        }
        (false, Origin::Source) => bail!(
            "kitchn {latest} is available, but {} was built from source: {FROM_SOURCE}",
            exe.display()
        ),
        (false, Origin::Release) => {}
    }
    // The boards and the watcher are restarted after the update is printed.
    crate::pipe::outlive_reader();
    println!("Downloading kitchn {latest} for {target}");
    let binary = fetch(&source, &asset, dir.path())?;
    replace(&exe, &binary, latest)?;
    println!(
        "Updated kitchn to {latest} (it was {installed}): {}",
        exe.display()
    );
    restart(&exe, crate::keepalive::PASS_LIMIT).with_context(|| {
        format!(
            "kitchn {latest} is installed, but not every board and watcher was restarted; \
             kitchn souschef ensure --all tries again, and kitchn watch --background starts \
             the watcher"
        )
    })?;
    println!("next: kitchn setup updates the agents' skill and the Rex palette");
    Ok(())
}

/// Downloads `asset` into `dir`, checks its sum, and returns the binary
/// unpacked from it.
fn fetch(source: &Source, asset: &Asset, dir: &Path) -> Result<PathBuf> {
    let archive = dir.join(asset.file());
    download(&source.archive(asset), &archive, ARCHIVE_MAX, LONG)?;
    let actual = Checksum::of(&archive)?;
    if actual != asset.checksum {
        bail!(
            "checksum mismatch for {}: expected {}, got {actual}. Nothing was installed.",
            asset.file(),
            asset.checksum
        );
    }
    let member = format!("{}/kitchn", asset.folder());
    let out = kitchn_core::child::output(
        Command::new("tar")
            .arg("-xzf")
            .arg(&archive)
            .arg("-C")
            .arg(dir)
            .arg(&member),
        SHORT,
    )
    .context("running tar")?;
    let binary = dir.join(&member);
    // Not through a link: only the archive's own file is installed.
    if !out.status.success() || !fs::symlink_metadata(&binary).is_ok_and(|m| m.is_file()) {
        bail!("{} does not contain {member}", asset.file());
    }
    Ok(binary)
}

/// Puts `binary` at `exe` in one rename, from a copy beside it that ran and
/// said it is `version`.
fn replace(exe: &Path, binary: &Path, version: Version) -> Result<()> {
    let dir = exe
        .parent()
        .with_context(|| format!("{} is in no folder", exe.display()))?;
    let mut staged = tempfile::Builder::new()
        .prefix(".kitchn.")
        .tempfile_in(dir)
        .with_context(|| {
            format!(
                "cannot write to {}, and kitchn never uses sudo: nothing was installed",
                dir.display()
            )
        })?;
    let copied = || format!("copying kitchn into {}", dir.display());
    let mut from = fs::File::open(binary).with_context(copied)?;
    std::io::copy(&mut from, &mut staged).with_context(copied)?;
    staged.flush().with_context(copied)?;
    staged
        .as_file()
        .set_permissions(fs::Permissions::from_mode(0o755))
        .with_context(copied)?;
    staged.as_file().sync_all().with_context(copied)?;
    // Closed: Linux runs no file that is open for writing.
    let staged = staged.into_temp_path();
    let says = said(&staged.display().to_string(), &["--version"])
        .context("the downloaded kitchn does not run; nothing was installed")?;
    if says != format!("kitchn {version}") {
        bail!("the downloaded kitchn says it is {says:?}, not {version}; nothing was installed");
    }
    staged
        .persist(exe)
        .with_context(|| format!("replacing {}", exe.display()))
}

/// Has the kitchn now at `exe` restart what still runs the old one. It says
/// what it restarts.
fn restart(exe: &Path, limit: Duration) -> Result<()> {
    let mut child = Command::new(exe)
        .args(["souschef", "ensure", "--all"])
        .spawn()
        .with_context(|| format!("running {}", exe.display()))?;
    match crate::bounded::wait(&mut child, Instant::now() + limit)
        .context("waiting for kitchn souschef ensure --all")?
    {
        Ended::Exited(status) if status.success() => Ok(()),
        Ended::Exited(status) => bail!("kitchn souschef ensure --all failed ({status})"),
        Ended::OutOfTime => bail!(
            "kitchn souschef ensure --all did not finish in {} s and was stopped",
            limit.as_secs()
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The SHA-256 of "abc", from FIPS 180-2.
    const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    fn v(s: &str) -> Version {
        s.parse().unwrap_or_else(|e| unreachable!("{e}"))
    }

    #[test]
    fn a_restart_that_hangs_or_fails_is_an_error_in_time() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let exe = tmp.path().join("kitchn");
        let restarted = |body: &str, limit| {
            crate::test_exe::write(&exe, &format!("#!/bin/sh\n{body}\n"));
            restart(&exe, Duration::from_secs(limit)).map_err(|e| format!("{e:#}"))
        };
        assert_eq!(restarted("exit 0", 60), Ok(()));
        let failed = restarted("exit 3", 60).err().unwrap_or_default();
        assert!(failed.contains("failed"), "{failed}");
        let hung = restarted("while :; do sleep 1; done", 1)
            .err()
            .unwrap_or_default();
        assert!(hung.contains("did not finish in 1 s"), "{hung}");
    }

    fn said_by<T: fmt::Debug>(r: Result<T>) -> String {
        r.map_or_else(|e| format!("{e:#}"), |v| unreachable!("{v:?}"))
    }

    #[test]
    fn versions_compare_by_number_not_by_text() {
        assert_eq!(Standing::of(v("0.0.9"), v("0.0.10")), Standing::Behind);
        assert_eq!(Standing::of(v("0.9.9"), v("1.0.0")), Standing::Behind);
        assert_eq!(Standing::of(v("0.0.1"), v("0.0.1")), Standing::Current);
        assert_eq!(Standing::of(v("0.10.0"), v("0.9.9")), Standing::Ahead);
    }

    #[test]
    fn a_checksum_is_the_files_sha256() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let file = tmp.path().join("f");
        fs::write(&file, "abc").unwrap_or_else(|e| unreachable!("{e}"));
        let sum = Checksum::of(&file).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(sum.to_string(), ABC);
        assert_eq!(ABC.parse::<Checksum>().ok(), Some(sum));
        fs::write(&file, "abd").unwrap_or_else(|e| unreachable!("{e}"));
        assert_ne!(Checksum::of(&file).ok(), Some(sum));
        assert!(Checksum::of(&tmp.path().join("none")).is_err());
    }

    #[test]
    fn a_malformed_checksum_is_refused() {
        let upper = ABC.to_uppercase();
        let long = format!("{ABC}0");
        let odd = format!("+{}", ABC.get(1..).unwrap_or_default());
        for bad in ["", "abc", upper.as_str(), long.as_str(), odd.as_str()] {
            assert!(bad.parse::<Checksum>().is_err(), "{bad}");
        }
    }

    #[test]
    fn a_release_gives_each_mac_its_own_archive() {
        let other = "0".repeat(64);
        let sums = format!(
            "{ABC}  kitchn-0.1.2-aarch64-apple-darwin.tar.gz\n{other}  kitchn-0.1.2-x86_64-apple-darwin.tar.gz\n"
        );
        let asset =
            Asset::find(&sums, Target::AppleSilicon).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(asset.version, v("0.1.2"));
        assert_eq!(asset.checksum.to_string(), ABC);
        assert_eq!(asset.file(), "kitchn-0.1.2-aarch64-apple-darwin.tar.gz");
        let intel = Asset::find(&sums, Target::Intel).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(intel.checksum.to_string(), other);
        // The latest names the version; the archive is that version's.
        assert_eq!(
            Source::GitHub.archive(&asset),
            "https://github.com/lemarier/kitchn/releases/download/v0.1.2/kitchn-0.1.2-aarch64-apple-darwin.tar.gz"
        );
    }

    #[test]
    fn a_release_that_is_not_as_expected_is_refused() {
        let line = format!("{ABC}  kitchn-0.1.2-aarch64-apple-darwin.tar.gz\n");
        let find = |sums: &str| said_by(Asset::find(sums, Target::AppleSilicon));
        assert!(find("").contains("no archive"));
        assert!(said_by(Asset::find(&line, Target::Intel)).contains("no archive"));
        assert!(find(&line.repeat(2)).contains("more than one"));
        assert!(find(&line.replace("0.1.2", "../x")).contains("not a version"));
        assert!(find(&line.replace("ba78", "zz78")).contains("not a SHA-256"));
    }

    #[test]
    fn the_processor_picks_the_target_also_under_rosetta() {
        let of = Target::from_machine;
        assert_eq!(
            of("Darwin", true, "x86_64").ok(),
            Some(Target::AppleSilicon)
        );
        assert_eq!(
            of("Darwin", false, "arm64").ok(),
            Some(Target::AppleSilicon)
        );
        assert_eq!(of("Darwin", false, "x86_64").ok(), Some(Target::Intel));
        assert!(said_by(of("Darwin", false, "ppc")).contains("ppc"));
        assert!(said_by(of("Linux", false, "x86_64")).contains("macOS only"));
    }

    #[test]
    fn only_https_and_local_files_are_read() {
        let of = |u: &str| Source::new(Some(u.into()));
        assert_eq!(Source::new(None).ok(), Some(Source::GitHub));
        assert_eq!(of("").ok(), Some(Source::GitHub));
        assert_eq!(
            of("file:///r/").ok().map(|s| s.sums()),
            Some("file:///r/SHA256SUMS".into())
        );
        for bad in ["http://acme.test", "-o/tmp/x", "ftp://acme.test"] {
            assert!(of(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn only_what_the_release_workflow_built_is_a_release() {
        assert_eq!(Origin::of(Some("release")), Origin::Release);
        for built in [None, Some(""), Some("Release"), Some("source")] {
            assert_eq!(Origin::of(built), Origin::Source, "{built:?}");
        }
    }

    #[test]
    fn a_binary_that_is_not_the_version_named_replaces_nothing() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let exe = tmp.path().join("bin").join("kitchn");
        fs::create_dir_all(tmp.path().join("bin")).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(&exe, "old").unwrap_or_else(|e| unreachable!("{e}"));
        let new = tmp.path().join("new");
        for (body, why) in [
            ("echo kitchn 0.0.2", "says it is"),
            ("exit 1", "does not run"),
        ] {
            crate::test_exe::write_file(&new, &format!("#!/bin/sh\n{body}\n"));
            let refused = said_by(replace(&exe, &new, v("0.0.3")));
            assert!(refused.contains(why), "{refused}");
            assert_eq!(fs::read_to_string(&exe).ok().as_deref(), Some("old"));
        }
        let left = fs::read_dir(tmp.path().join("bin")).map_or(0, Iterator::count);
        assert_eq!(left, 1, "no copy left beside it");
    }
}
