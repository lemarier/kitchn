//! A pane's rows as its text and, when read with its style codes (VT), what
//! tells an agent's prompt from other text: the background behind a row, and
//! whether its text is drawn dim.

/// The background a cell is drawn on, when it is not the terminal's own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Shade {
    /// One of the palette's colours.
    Indexed(u8),
    /// A colour of its own.
    Rgb(u8, u8, u8),
}

/// One row of the screen.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Row {
    /// Its text, without trailing blanks.
    pub(super) text: String,
    /// The background its first cell is drawn on. A shaded box starts at
    /// the pane's first column; a highlight or a cursor in it does not.
    pub(super) shade: Option<Shade>,
    /// Whether all its text after the first cell, where a prompt has its
    /// mark, is drawn dim. Never known from plain text.
    pub(super) dim: bool,
}

/// The rows of `screen` as plain text.
pub(super) fn plain(screen: &str) -> Vec<Row> {
    screen
        .lines()
        .map(|l| Row {
            text: l.trim_end().to_owned(),
            shade: None,
            dim: false,
        })
        .collect()
}

/// The last `most` rows of `vt`, a screen with its style codes.
pub(super) fn styled(vt: &str, most: usize) -> Vec<Row> {
    let skip = vt.lines().count().saturating_sub(most);
    let mut style = Style::default();
    vt.lines().skip(skip).map(|l| style.row(l)).collect()
}

/// The style in force where the text is read.
#[derive(Debug, Clone, Copy, Default)]
struct Style {
    shade: Option<Shade>,
    dim: bool,
    /// Whether text has a colour of its own.
    coloured: bool,
}

impl Style {
    /// Reads one row, keeping the style it ends in.
    fn row(&mut self, line: &str) -> Row {
        let mut row = Row {
            dim: true,
            ..Row::default()
        };
        let mut rest = line;
        while let Some(c) = rest.chars().next() {
            rest = rest.get(c.len_utf8()..).unwrap_or_default();
            if c == '\u{1b}' {
                rest = self.escape(rest, &mut row);
            } else if !c.is_control() {
                self.cell(c, &mut row);
            }
        }
        row.text.truncate(row.text.trim_end().len());
        row
    }

    /// Adds a cell holding `c` to `row`. Codex scatters coloured braille
    /// dots over its shaded box for some seconds after it starts: no text,
    /// so blanks. Text someone types there has no colour of its own.
    fn cell(self, c: char, row: &mut Row) {
        let sparkle = is_sparkle(c) && self.coloured && self.shade.is_some();
        let c = if sparkle { ' ' } else { c };
        if row.text.is_empty() {
            row.shade = self.shade;
        } else if !c.is_whitespace() {
            row.dim &= self.dim;
        }
        row.text.push(c);
    }

    /// Reads the escape sequence `after` begins with, its ESC already read;
    /// what follows it.
    fn escape<'a>(&mut self, after: &'a str, row: &mut Row) -> &'a str {
        if let Some(csi) = after.strip_prefix('[') {
            let Some(end) = csi.find(|c: char| ('@'..='~').contains(&c)) else {
                return "";
            };
            let (codes, rest) = csi.split_at(end);
            let mut rest = rest.chars();
            match rest.next() {
                Some('m') => self.select(codes),
                // The cursor steps over cells nothing was drawn in.
                Some('C') => {
                    for _ in 0..codes.parse::<u16>().unwrap_or(1).max(1) {
                        Self::default().cell(' ', row);
                    }
                }
                Some(_) | None => {}
            }
            return rest.as_str();
        }
        if let Some(osc) = after.strip_prefix(']') {
            return osc
                .split_once('\u{7}')
                .into_iter()
                .chain(osc.split_once("\u{1b}\\"))
                .map(|(_, rest)| rest)
                .max_by_key(|rest| rest.len())
                .unwrap_or_default();
        }
        let mut rest = after.chars();
        rest.next();
        rest.as_str()
    }

    /// Applies the style codes of one `ESC [ … m`; a private sequence, which
    /// has more than numbers in it, is no style.
    fn select(&mut self, codes: &str) {
        if !codes.chars().all(|c| c.is_ascii_digit() || c == ';') {
            return;
        }
        let mut codes = codes.split(';').map(|c| c.parse::<u8>().unwrap_or(0));
        while let Some(code) = codes.next() {
            match code {
                0 => *self = Self::default(),
                2 => self.dim = true,
                22 => self.dim = false,
                40..=47 => self.shade = Some(Shade::Indexed(code - 40)),
                100..=107 => self.shade = Some(Shade::Indexed(code - 100 + 8)),
                49 => self.shade = None,
                30..=37 | 90..=97 => self.coloured = true,
                39 => self.coloured = false,
                // A colour: its own numbers follow.
                38 => self.coloured = colour(&mut codes).is_some(),
                58 => {
                    colour(&mut codes);
                }
                48 => self.shade = colour(&mut codes),
                _ => {}
            }
        }
    }
}

/// Whether `c` is one of the braille dots Codex decorates its box with.
pub(super) const fn is_sparkle(c: char) -> bool {
    matches!(c, '\u{2800}'..='\u{28ff}')
}

/// The colour whose numbers `codes` goes on with: `2;r;g;b` or `5;n`.
fn colour(codes: &mut impl Iterator<Item = u8>) -> Option<Shade> {
    match codes.next()? {
        2 => Some(Shade::Rgb(codes.next()?, codes.next()?, codes.next()?)),
        5 => Some(Shade::Indexed(codes.next()?)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(vt: &str) -> Row {
        styled(vt, 1)
            .pop()
            .unwrap_or_else(|| unreachable!("no row in {vt:?}"))
    }

    #[test]
    fn every_way_to_set_a_background_is_read_and_a_text_colour_is_none() {
        for (codes, shade) in [
            ("48;2;65;69;76", Some(Shade::Rgb(65, 69, 76))),
            ("48;5;254", Some(Shade::Indexed(254))),
            ("47", Some(Shade::Indexed(7))),
            ("100", Some(Shade::Indexed(8))),
            ("1;38;5;12;48;5;3", Some(Shade::Indexed(3))),
            // Numbers of a text or underline colour are no codes.
            ("38;2;48;5;7", None),
            ("58;5;47", None),
            ("44;49", None),
            ("44;0", None),
            ("", None),
            ("?47", None),
        ] {
            assert_eq!(row(&format!("\u{1b}[{codes}mx")).shade, shade, "{codes}");
        }
    }

    #[test]
    fn text_is_dim_only_when_all_of_it_past_the_mark_is() {
        assert!(row("\u{1b}[1m›\u{1b}[0m \u{1b}[2mAsk it\u{1b}[0m   ").dim);
        assert!(!row("› \u{1b}[2mAsk\u{1b}[22m it").dim);
        assert!(!row("› Ask it").dim);
        // The 2 of a colour is not dim.
        assert!(!row("› \u{1b}[38;2;1;2;3mAsk it").dim);
        assert!(plain("› Ask it").iter().all(|r| !r.dim));
    }

    #[test]
    fn coloured_dots_on_a_background_are_blanks_and_typed_ones_are_text() {
        for (vt, text) in [
            ("\u{1b}[44;38;2;1;2;3m⢀ ⠁", ""),
            ("\u{1b}[44;31m⢀\u{1b}[39m⠁", " ⠁"),
            ("\u{1b}[44m⢀ ⠁", "⢀ ⠁"),
            ("\u{1b}[31m⢀ ⠁", "⢀ ⠁"),
            ("\u{1b}[44;31mhi", "hi"),
        ] {
            assert_eq!(row(vt).text, text, "{vt:?}");
        }
    }

    #[test]
    fn skipped_cells_are_blanks_with_no_background_and_other_codes_no_text() {
        let skipped = row("\u{1b}[44m\u{1b}[2Cone\u{1b}[Ctwo\r");
        assert_eq!((skipped.text.as_str(), skipped.shade), ("  one two", None));
        for vt in [
            "\u{1b}]8;;https://acme.example\u{1b}\\link\u{1b}]8;;\u{1b}\\",
            "\u{1b}]0;title\u{7}li\u{1b}[Knk",
            "\u{1b}(link\u{1b}[",
            "link\u{1b}]0;never ended",
        ] {
            let text = row(vt).text;
            assert!(text == "link" || text == "ink", "{vt:?}: {text}");
        }
    }

    #[test]
    fn a_style_lasts_over_rows_and_only_the_last_rows_are_read() {
        let rows = styled("gone\n\u{1b}[44mone\n   \ntwo\u{1b}[0m\n\n", 4);
        let read: Vec<(&str, Option<Shade>)> =
            rows.iter().map(|r| (r.text.as_str(), r.shade)).collect();
        let blue = Some(Shade::Indexed(4));
        assert_eq!(read, [("one", blue), ("", blue), ("two", blue), ("", None)]);
    }
}
