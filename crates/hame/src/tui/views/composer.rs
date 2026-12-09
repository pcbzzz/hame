//! The message box.

use hame_proto::control::session::SendMode;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::KeyEvent;
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;
use ratatui::widgets::{Block, BorderType, Widget};
use ratatui_textarea::{TextArea, WrapMode};
use unicode_width::UnicodeWidthStr;

use super::{Outcome, View};
use crate::tui::action::Action;
use crate::tui::keymap::{Bound, Context, Keymap};
use crate::tui::render::Renderable;

/// Most rows of text shown before the box scrolls.
const MAX_ROWS: u16 = 10;

pub struct Composer {
    text: TextArea<'static>,
    /// The border's style, which shows the permission mode.
    pub border: Style,
}

impl Default for Composer {
    fn default() -> Self {
        Self {
            text: area(Vec::new()),
            border: Style::new().dim(),
        }
    }
}

/// A text area set up for the composer: wrapping, and the terminal's own cursor in place of
/// a drawn one, so input methods place their candidates at it.
fn area(lines: Vec<String>) -> TextArea<'static> {
    let mut area = TextArea::new(lines);
    area.set_wrap_mode(WrapMode::Glyph);
    area.set_cursor_line_style(Style::new());
    area.set_cursor_style(Style::new());

    area
}

impl Composer {
    pub fn text(&self) -> String {
        self.text.lines().join("\n")
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Replaces the text, with the cursor at its end.
    pub fn set(&mut self, text: &str) {
        let mut area = area(text.split('\n').map(str::to_string).collect());
        area.move_cursor(ratatui_textarea::CursorMove::Bottom);
        area.move_cursor(ratatui_textarea::CursorMove::End);
        self.text = area;
    }

    fn block(&self) -> Block<'static> {
        Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(self.border)
    }

    /// Rows the text wraps to at `width` columns.
    fn rows(&self, width: u16) -> u16 {
        let width = usize::from(width.max(1));
        self.text
            .lines()
            .iter()
            .map(|line| line.width().max(1).div_ceil(width) as u16)
            .sum()
    }
}

impl View for Composer {
    fn key(&mut self, key: KeyEvent, keymap: &Keymap) -> Outcome {
        let action = match keymap.lookup(Context::Composer, key, self.is_empty()) {
            Some(Bound::Send) => Action::Submit(SendMode::Steer),
            Some(Bound::Queue) => Action::Submit(SendMode::Queue),
            Some(Bound::SendNow) => Action::Submit(SendMode::Now),
            Some(Bound::NewLine) => {
                self.text.insert_newline();
                return Outcome::Handled(None);
            }
            Some(Bound::Interrupt) => Action::Interrupt,
            Some(Bound::Clear) => Action::Clear,
            Some(Bound::TakeBack) => Action::TakeBack,
            Some(Bound::Help) => Action::Help,
            Some(Bound::Expand) => Action::Expand,
            Some(Bound::ExpandTasks) => Action::ExpandTasks,
            Some(Bound::CycleMode) => Action::CycleMode,
            Some(Bound::PageUp) => Action::Scroll(-1),
            Some(Bound::PageDown) => Action::Scroll(1),
            Some(_) | None => {
                self.text.input(key);
                return Outcome::Handled(None);
            }
        };

        Outcome::Handled(Some(action))
    }

    fn paste(&mut self, text: &str) -> Outcome {
        self.text
            .insert_str(text.replace("\r\n", "\n").replace('\r', "\n"));

        Outcome::Handled(None)
    }
}

impl Renderable for Composer {
    fn render(&self, area: Rect, buf: &mut Buffer) {
        let block = self.block();
        let inner = block.inner(area);
        block.render(area, buf);
        (&self.text).render(inner, buf);
    }

    fn height(&self, width: u16) -> u16 {
        self.rows(width.saturating_sub(2)).clamp(1, MAX_ROWS) + 2
    }

    fn cursor(&self, area: Rect) -> Option<Position> {
        let inner = self.block().inner(area);
        let cursor = self.text.screen_cursor();
        // Where the text area scrolled to in its last render.
        let (top, left) = self.text.scroll_offset();
        let col = (cursor.col as u16).saturating_sub(left);
        let row = (cursor.row as u16).saturating_sub(top);

        Some(Position {
            x: inner.x + col.min(inner.width.saturating_sub(1)),
            y: inner.y + row.min(inner.height.saturating_sub(1)),
        })
    }
}
