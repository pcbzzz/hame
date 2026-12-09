//! Changes to a file as colored diff lines.

use ratatui::style::{Color, Style};
use ratatui::text::Line;

use super::theme;

const ADDED: Style = Style::new().fg(Color::Green);
const REMOVED: Style = Style::new().fg(Color::Red);

/// The lines that changed between `old` and `new`, with a little context. Edits carry only
/// the text they change, not where it is in the file, so lines aren't numbered.
pub fn diff(old: &str, new: &str) -> Vec<Line<'static>> {
    let patch = diffy::create_patch(old, new);
    let mut lines = Vec::new();

    for hunk in patch.hunks() {
        if !lines.is_empty() {
            lines.push(Line::styled("  ⋮", theme::DIM));
        }
        for line in hunk.lines() {
            let (mark, text, style) = match line {
                diffy::Line::Context(text) => (' ', text, theme::DIM),
                diffy::Line::Delete(text) => ('-', text, REMOVED),
                diffy::Line::Insert(text) => ('+', text, ADDED),
            };
            let text = text.trim_end_matches('\n');
            lines.push(Line::styled(format!("{mark} {text}"), style));
        }
    }

    lines
}
