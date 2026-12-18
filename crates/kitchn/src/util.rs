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

pub use kitchn_core::{now_utc, unix_from_utc, utc_from_unix};

/// One line for the palette's notification (`KR_SAY` names the file).
pub fn say(msg: &str) {
    if let Some(path) = std::env::var_os("KR_SAY").filter(|v| !v.is_empty()) {
        // Best effort: the summary is a courtesy; the command's own output stands.
        let _ = std::fs::write(path, format!("{msg}\n"));
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn human_sizes() {
        assert_eq!(human_kb(0), "0M");
        assert_eq!(human_kb(348_160), "340M");
        assert_eq!(human_kb(1_572_864), "1.5G");
    }
}
