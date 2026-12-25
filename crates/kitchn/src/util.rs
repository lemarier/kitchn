//! Small helpers shared by the commands.

use std::fmt;
use std::fs;
use std::path::Path;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::{Context as _, Result, bail};
use kitchn_core::Home;

/// Ends the program with this exit code; `kitchn wait`'s codes say why it stopped.
#[derive(Debug)]
pub struct Exit(pub u8);

impl fmt::Display for Exit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "exit {}", self.0)
    }
}

impl std::error::Error for Exit {}

pub use kitchn_core::{unix_from_utc, utc_from_unix};

thread_local! {
    /// A fixed "now" for this thread: the board's demo and its snapshots
    /// draw ages against it. Unset everywhere else.
    static FROZEN: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

/// Fixes this thread's clock at `at` (seconds since 1970), or frees it.
pub fn freeze_clock(at: Option<u64>) {
    FROZEN.with(|f| f.set(at));
}

/// Now, in seconds since 1970: this thread's fixed clock when set.
pub fn now_secs() -> u64 {
    FROZEN.with(std::cell::Cell::get).unwrap_or_else(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs())
    })
}

/// Now, in UTC, as `2026-12-17T14:05:09Z`: this thread's fixed clock when set.
pub fn now_utc() -> String {
    FROZEN
        .with(std::cell::Cell::get)
        .map_or_else(kitchn_core::now_utc, utc_from_unix)
}

/// One line for the palette's notification (`KR_SAY` names the file).
pub fn say(msg: &str) {
    if let Some(path) = std::env::var_os("KR_SAY").filter(|v| !v.is_empty()) {
        // Best effort: the summary is a courtesy; the command's own output stands.
        let _ = kitchn_core::private::write(path, format!("{msg}\n"));
    }
}

/// Whether `folders`, a folder of `home` and one in it, are there and the
/// house's own: neither is a link, and the inner one is inside the house
/// once resolved. `false`: one does not exist.
///
/// # Errors
/// When one is a link, is no folder, leads outside the house or cannot be
/// read.
pub fn own_folder(home: &Home, folders: [&Path; 2]) -> Result<bool> {
    for path in folders {
        match fs::symlink_metadata(path) {
            Ok(m) if m.file_type().is_symlink() => bail!(
                "{} is a link: kitchn reads and writes nothing through it",
                path.display()
            ),
            Ok(m) if !m.is_dir() => bail!("{} is not a folder", path.display()),
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }
    let resolve = |path: &Path| {
        path.canonicalize()
            .with_context(|| format!("resolving {}", path.display()))
    };
    let house = resolve(home.root())?;
    let [_, inner] = folders;
    let resolved = resolve(inner)?;
    if !resolved.starts_with(&house) {
        bail!(
            "{} resolves outside the house ({}): kitchn reads and writes nothing there",
            inner.display(),
            resolved.display()
        );
    }
    Ok(true)
}

/// The most `kitchn redact` reads; what follows is dropped, not passed on
/// unfiltered.
const MAX_REDACT_BYTES: u64 = 4 << 20;

/// `kitchn redact`: stdin to stdout with secrets taken out (see
/// [`kitchn_core::redact`]), the whole input at once so a private key cut
/// over lines is still found.
///
/// # Errors
/// When stdin cannot be read or stdout written.
pub fn run_redact() -> anyhow::Result<()> {
    use std::io::{Read as _, Write as _};
    let mut raw = Vec::new();
    std::io::stdin()
        .take(MAX_REDACT_BYTES)
        .read_to_end(&mut raw)?;
    let text = String::from_utf8_lossy(&raw);
    let mut out = std::io::stdout().lock();
    out.write_all(kitchn_core::redact(&text).as_bytes())?;
    out.flush()?;
    Ok(())
}

/// A size in KiB as `1.5G` or `340M`.
pub fn human_kb(kb: u64) -> String {
    if kb >= 1_048_576 {
        let tenths = kb * 10 / 1_048_576;
        format!("{}.{}G", tenths / 10, tenths % 10)
    } else {
        format!("{}M", kb / 1_024)
    }
}

/// `f` of each of `items`, at most `most` at once: they are taken in their
/// order, and the answers are in it.
pub fn side_by_side<T: Sync, R: Send + Sync>(
    items: &[T],
    most: usize,
    f: impl Fn(&T) -> R + Sync,
) -> Vec<R> {
    let next = AtomicUsize::new(0);
    let done: Vec<OnceLock<R>> = items.iter().map(|_| OnceLock::new()).collect();
    let work = || {
        loop {
            let i = next.fetch_add(1, Ordering::Relaxed);
            let Some((item, slot)) = items.get(i).zip(done.get(i)) else {
                break;
            };
            slot.get_or_init(|| f(item));
        }
    };
    std::thread::scope(|s| {
        for _ in 0..most.max(1).min(items.len()) {
            s.spawn(work);
        }
    });
    // None is empty: the scope passes on a panic of any of its threads.
    done.into_iter().filter_map(OnceLock::into_inner).collect()
}

/// A GitHub token's shape for redaction tests, built at run time so no
/// token-shaped literal sits in the source.
#[cfg(test)]
pub(crate) fn fake_github_token() -> String {
    format!("gh{}_{}", 'p', "a".repeat(36))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frozen_clock_holds_until_freed() {
        freeze_clock(Some(1_797_606_000));
        assert_eq!(now_secs(), 1_797_606_000);
        assert_eq!(now_utc(), utc_from_unix(1_797_606_000));
        freeze_clock(None);
        assert_ne!(now_secs(), 1_797_606_000);
    }

    #[test]
    fn work_runs_side_by_side_within_its_bound_and_keeps_its_order() {
        use std::time::{Duration, Instant};
        let (running, peak) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let items: Vec<usize> = (0..12).collect();
        let doubled = side_by_side(&items, 3, |i| {
            let now = running.fetch_add(1, Ordering::SeqCst) + 1;
            peak.fetch_max(now, Ordering::SeqCst);
            // Held until as many run as may, so the peak is no luck.
            let until = Instant::now() + Duration::from_secs(60);
            while peak.load(Ordering::SeqCst) < 3 && Instant::now() < until {
                std::thread::yield_now();
            }
            running.fetch_sub(1, Ordering::SeqCst);
            i * 2
        });
        assert_eq!(doubled, items.iter().map(|i| i * 2).collect::<Vec<_>>());
        assert_eq!(peak.into_inner(), 3);
    }

    #[test]
    fn no_work_is_no_answer_and_a_bound_of_none_still_works() {
        assert_eq!(side_by_side(&[] as &[u8], 3, |n| *n), [] as [u8; 0]);
        assert_eq!(side_by_side(&[1, 2], 0, |n| *n), [1, 2]);
    }

    #[test]
    fn human_sizes() {
        assert_eq!(human_kb(0), "0M");
        assert_eq!(human_kb(348_160), "340M");
        assert_eq!(human_kb(1_572_864), "1.5G");
    }
}
