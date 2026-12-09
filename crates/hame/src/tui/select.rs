//! Selecting with the mouse: a drag picks screen cells in reading order, and letting go
//! copies their text to the clipboard.

use std::io::Write;

use base64::Engine;
use ratatui::buffer::Buffer;
use ratatui::layout::Position;
use ratatui::style::Modifier;

/// A drag from where the button went down to where the pointer is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Selection {
    pub start: Position,
    pub end: Position,
}

impl Selection {
    pub fn at(position: Position) -> Self {
        Self {
            start: position,
            end: position,
        }
    }

    /// The ends in reading order.
    fn ordered(&self) -> (Position, Position) {
        let key = |p: &Position| (p.y, p.x);
        match key(&self.start) <= key(&self.end) {
            true => (self.start, self.end),
            false => (self.end, self.start),
        }
    }

    /// The columns selected on `row` of a screen `width` wide, end exclusive.
    fn columns(&self, row: u16, width: u16) -> Option<(u16, u16)> {
        let (first, last) = self.ordered();
        if row < first.y || row > last.y {
            return None;
        }
        let from = if row == first.y { first.x } else { 0 };
        let to = if row == last.y { last.x + 1 } else { width };

        Some((from, to.min(width)))
    }

    /// Shows the selection reversed.
    pub fn highlight(&self, buf: &mut Buffer) {
        let area = buf.area;
        for row in area.top()..area.bottom() {
            let Some((from, to)) = self.columns(row, area.width) else {
                continue;
            };
            for col in from..to {
                if let Some(cell) = buf.cell_mut((col, row)) {
                    cell.modifier.toggle(Modifier::REVERSED);
                }
            }
        }
    }

    /// The selected text, each row's trailing blanks dropped.
    pub fn text(&self, buf: &Buffer) -> String {
        let area = buf.area;
        let mut rows = Vec::new();
        for row in area.top()..area.bottom() {
            let Some((from, to)) = self.columns(row, area.width) else {
                continue;
            };
            let text: String = (from..to)
                .filter_map(|col| buf.cell((col, row)))
                .map(|cell| cell.symbol())
                .collect();
            rows.push(text.trim_end().to_string());
        }

        rows.join("\n")
    }
}

/// Puts `text` on the clipboard: the system's, or over SSH the local terminal's, through
/// OSC 52.
pub fn copy(text: &str) -> anyhow::Result<()> {
    if std::env::var_os("SSH_CONNECTION").is_some() || std::env::var_os("SSH_TTY").is_some() {
        let encoded = base64::engine::general_purpose::STANDARD.encode(text);
        let mut out = std::io::stdout();
        write!(out, "\x1b]52;c;{encoded}\x07")?;
        out.flush()?;
        return Ok(());
    }
    arboard::Clipboard::new()?.set_text(text)?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use ratatui::layout::Rect;

    use super::*;

    #[test]
    fn a_drag_upward_across_rows_copies_the_same_text_as_one_downward() {
        let mut buf = Buffer::empty(Rect::new(0, 0, 10, 3));
        buf.set_string(0, 0, "first", ratatui::style::Style::new());
        buf.set_string(0, 1, "second row", ratatui::style::Style::new());
        buf.set_string(0, 2, "third", ratatui::style::Style::new());
        let down = Selection {
            start: Position::new(2, 0),
            end: Position::new(2, 2),
        };
        let up = Selection {
            start: down.end,
            end: down.start,
        };

        let (text_down, text_up) = (down.text(&buf), up.text(&buf));

        assert_eq!(text_down, "rst\nsecond row\nthi");
        assert_eq!(text_up, text_down);
    }
}
