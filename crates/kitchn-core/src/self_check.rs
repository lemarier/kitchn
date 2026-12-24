//! The cook's self-check: the questions its brief asks of its own diff
//! before it reports, and whether a report answers each of them.
//!
//! The questions live in one template, `parts/self-check.md`, as
//! `- **Label**: question` lines; this module reads the labels from that
//! same text, so the brief and the check of the report never disagree.

/// The template the questions are written in.
const TEMPLATE: &str = include_str!("../templates/parts/self-check.md");

/// The report field the answers go under.
pub const SELF_CHECK_FIELD: &str = "Self-check";

/// The labels of the self-check's questions, in the brief's order.
#[must_use]
pub fn self_check_labels() -> Vec<&'static str> {
    labels_in(TEMPLATE)
}

/// The labels of `- **Label**: question` lines in `template`.
fn labels_in(template: &str) -> Vec<&str> {
    template
        .lines()
        .filter_map(|l| l.strip_prefix("- **")?.split_once("**:"))
        .map(|(label, _)| label.trim())
        .filter(|label| !label.is_empty())
        .collect()
}

/// The self-check questions `report` leaves unanswered, by label: all of
/// them when it has no `Self-check:` field. An answer is a `- Label: …`
/// line under the field with something after the colon other than the
/// brief's placeholder.
#[must_use]
pub fn self_check_missing(report: &str) -> Vec<&'static str> {
    let section = section(report);
    self_check_labels()
        .into_iter()
        .filter(|label| !section.iter().any(|l| answers(l, label)))
        .collect()
}

/// A report line without its list marker and emphasis: `- **Base**: x`
/// reads `Base: x`.
fn bare(line: &str) -> String {
    let l = line.trim_start();
    let l = l
        .strip_prefix("- ")
        .or_else(|| l.strip_prefix("* "))
        .unwrap_or(l);
    l.replace("**", "").trim().to_owned()
}

/// The lines of the report's `Self-check:` field: from its line to the
/// next field (a line that is not a list item and names another field).
fn section(report: &str) -> Vec<String> {
    let mut lines = report.lines();
    let Some(first) = lines.by_ref().find(|l| {
        bare(l.trim_start_matches('#'))
            .strip_prefix(SELF_CHECK_FIELD)
            .is_some_and(|rest| rest.starts_with(':'))
    }) else {
        return Vec::new();
    };
    // The answers may start on the field's own line.
    let own = bare(first.trim_start_matches('#'));
    let mut out: Vec<String> = own
        .split_once(':')
        .map(|(_, rest)| rest.trim().to_owned())
        .filter(|rest| !rest.is_empty())
        .into_iter()
        .collect();
    let labels = self_check_labels();
    for l in lines {
        let item = l.trim_start().starts_with("- ") || l.trim_start().starts_with("* ");
        let answer = labels.iter().any(|label| answers(l, label));
        if !item && !answer && is_field(l) {
            break;
        }
        out.push(l.to_owned());
    }
    out
}

/// Whether `line` starts another report field (`Inspection: …`).
fn is_field(line: &str) -> bool {
    let l = bare(line.trim_start_matches('#'));
    l.split_once(':').is_some_and(|(name, _)| {
        !name.is_empty()
            && name.chars().next().is_some_and(char::is_uppercase)
            && name
                .chars()
                .all(|c| c.is_alphanumeric() || c == '-' || c == ' ')
    })
}

/// Whether `line` answers the question `label`.
fn answers(line: &str, label: &str) -> bool {
    let l = bare(line);
    let Some(rest) = l.strip_prefix(label) else {
        return false;
    };
    let Some(answer) = rest.strip_prefix(':') else {
        return false;
    };
    let answer = answer.trim();
    !answer.is_empty() && answer != "…" && !(answer.starts_with('<') && answer.ends_with('>'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn full(prefix: &str) -> String {
        let answers = self_check_labels()
            .iter()
            .map(|l| format!("{prefix}{l}: checked, nothing found"))
            .collect::<Vec<_>>()
            .join("\n");
        format!("Outcome: draft\nChecks: just check\nSelf-check:\n{answers}\nInspection: none\n")
    }

    #[test]
    fn the_labels_come_from_the_template() {
        let labels = self_check_labels();
        assert!(labels.len() >= 8, "{labels:?}");
        assert_eq!(labels.first(), Some(&"Base"));
        for want in [
            "Races",
            "Authority",
            "Effects",
            "Environment",
            "Load",
            "Untrusted",
            "History",
        ] {
            assert!(labels.contains(&want), "{want} in {labels:?}");
        }
    }

    #[test]
    fn a_report_answering_each_question_misses_none() {
        assert_eq!(self_check_missing(&full("- ")), Vec::<&str>::new());
        assert_eq!(self_check_missing(&full("* **")), Vec::<&str>::new());
        // Under a heading, as some agents write it.
        let headed = full("- ").replace("Self-check:", "## Self-check:");
        assert_eq!(self_check_missing(&headed), Vec::<&str>::new());
        // Without list markers too.
        assert_eq!(self_check_missing(&full("")), Vec::<&str>::new());
    }

    #[test]
    fn a_report_without_the_field_misses_every_question() {
        assert_eq!(
            self_check_missing("Outcome: draft\nHead: abc\n"),
            self_check_labels()
        );
        assert_eq!(self_check_missing(""), self_check_labels());
    }

    #[test]
    fn blank_placeholder_and_out_of_section_answers_do_not_count() {
        let report = full("- ")
            .replace("- Races: checked, nothing found", "- Races:")
            .replace("- Load: checked, nothing found", "- Load: <one line>")
            .replace("- Tests: checked, nothing found", "- Tests: …");
        assert_eq!(self_check_missing(&report), ["Races", "Load", "Tests"]);
        // An answer under another field is not the self-check's.
        let elsewhere = "Self-check:\nLimitations:\n- Base: fine\n";
        assert!(self_check_missing(elsewhere).contains(&"Base"));
    }

    #[test]
    fn labels_are_only_read_from_bold_list_items() {
        assert_eq!(
            labels_in("- **A**: q\n- B: not a question\n**C**: no\n- ****: empty\n"),
            ["A"]
        );
    }
}
