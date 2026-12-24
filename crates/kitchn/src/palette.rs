//! The one palette of kitchn's screens: the board, its views and
//! `kitchn setup`. Only the terminal's sixteen named colours, so each
//! theme, light or dark, draws them in its own readable shades; quiet text
//! is dimmed, never a fixed grey.

use ratatui::style::{Color, Modifier, Style};

/// The one accent: selection, the current view, keys.
pub const ACCENT: Color = Color::Cyan;
/// Waiting on the owner.
pub const ASK: Color = Color::Magenta;
/// Broke.
pub const BAD: Color = Color::Red;
/// At work.
pub const BUSY: Color = Color::Blue;
/// Finished well.
pub const GOOD: Color = Color::Green;
/// Close to a limit: usage near its cap, a window too small. The normal
/// (not bright) yellow, which light themes darken.
pub const WARN: Color = Color::Yellow;
/// Plain text, in the terminal's own colour.
pub const TEXT: Color = Color::Reset;

/// Quiet text: dimmed in whatever colour the terminal uses for text.
#[must_use]
pub fn quiet() -> Style {
    Style::new().add_modifier(Modifier::DIM)
}

/// A highlighted choice: the accent behind the text, reversed, so it reads
/// on either background.
#[must_use]
pub fn chosen() -> Style {
    Style::new()
        .fg(ACCENT)
        .add_modifier(Modifier::REVERSED | Modifier::BOLD)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_palette_uses_only_named_colours() {
        for c in [ACCENT, ASK, BAD, BUSY, GOOD, WARN, TEXT] {
            assert!(
                !matches!(c, Color::Rgb(..) | Color::Indexed(_)),
                "{c:?} is fixed and ignores the theme"
            );
        }
        // Bright yellow and greys vanish on a light background.
        for c in [ACCENT, ASK, BAD, BUSY, GOOD, WARN] {
            assert!(!matches!(
                c,
                Color::LightYellow | Color::Gray | Color::DarkGray | Color::White
            ));
        }
    }

    #[test]
    fn quiet_and_chosen_carry_no_fixed_colour() {
        assert_eq!(quiet().fg, None);
        assert!(quiet().add_modifier.contains(Modifier::DIM));
        assert!(chosen().add_modifier.contains(Modifier::REVERSED));
        assert_eq!(chosen().bg, None);
    }
}
