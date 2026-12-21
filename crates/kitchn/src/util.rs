//! Small helpers shared by the commands.

use std::fmt;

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
    fn human_sizes() {
        assert_eq!(human_kb(0), "0M");
        assert_eq!(human_kb(348_160), "340M");
        assert_eq!(human_kb(1_572_864), "1.5G");
    }
}
