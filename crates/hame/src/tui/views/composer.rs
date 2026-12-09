//! The message box. Long pastes collapse to a placeholder and pasted images show as
//! `[Image #1]`; both are put back or attached when the message is sent.

use hame_proto::control::session::SendMode;
use hame_proto::conversation::Attachment;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;
use ratatui::widgets::{Block, BorderType, Widget};
use ratatui_textarea::{DataCursor, TextArea, WrapMode};
use unicode_width::UnicodeWidthStr;

use super::{Outcome, View};
use crate::tui::action::Action;
use crate::tui::keymap::{Bound, Context, Keymap};
use crate::tui::render::Renderable;

/// Most rows of text shown before the box scrolls.
const MAX_ROWS: u16 = 10;
/// Pastes longer than this many characters, or lines, collapse to a placeholder.
const PASTE_CHARS: usize = 800;
const PASTE_LINES: usize = 3;

pub struct Composer {
    text: TextArea<'static>,
    /// The border's style, which shows the permission mode.
    pub border: Style,
    /// Collapsed pastes, by placeholder.
    pastes: Vec<(String, String)>,
    /// Pasted images, by placeholder.
    images: Vec<(String, Attachment)>,
    /// Which earlier message is shown, counting back from the newest, while browsing them.
    recalled: Option<usize>,
}

impl Default for Composer {
    fn default() -> Self {
        Self {
            text: area(Vec::new()),
            border: Style::new().dim(),
            pastes: Vec::new(),
            images: Vec::new(),
            recalled: None,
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

    /// The message to send: the text with pastes put back, and the images it still refers to.
    pub fn message(&self) -> (String, Vec<Attachment>) {
        let mut text = self.text();
        for (placeholder, paste) in &self.pastes {
            text = text.replacen(placeholder, paste, 1);
        }
        let images = self
            .images
            .iter()
            .filter(|(placeholder, _)| text.contains(placeholder.as_str()))
            .map(|(_, image)| image.clone())
            .collect();

        (text, images)
    }

    /// Replaces the text, with the cursor at its end, forgetting pastes and images.
    pub fn set(&mut self, text: &str) {
        let mut area = area(text.split('\n').map(str::to_string).collect());
        area.move_cursor(ratatui_textarea::CursorMove::Bottom);
        area.move_cursor(ratatui_textarea::CursorMove::End);
        self.text = area;
        self.pastes.clear();
        self.images.clear();
        self.recalled = None;
    }

    /// Shows an earlier message, `index` back from the newest, for browsing with Up and Down.
    pub fn recall(&mut self, text: &str, index: usize) {
        self.set(text);
        self.recalled = Some(index);
    }

    /// Adds a pasted image at the cursor.
    pub fn add_image(&mut self, image: Attachment) {
        let placeholder = format!("[Image #{}]", self.images.len() + 1);
        self.text.insert_str(&placeholder);
        self.images.push((placeholder, image));
    }

    /// The word the cursor ends, e.g. `@src/ma` or `/mo`.
    pub fn word(&self) -> &str {
        let DataCursor(row, col) = self.text.cursor();
        let line = &self.text.lines()[row];
        let end = line
            .char_indices()
            .nth(col)
            .map_or(line.len(), |(at, _)| at);
        let start = line[..end]
            .rfind(char::is_whitespace)
            .map_or(0, |at| at + 1);

        &line[start..end]
    }

    /// Replaces the word the cursor ends with `text`.
    pub fn replace_word(&mut self, text: &str) {
        for _ in 0..self.word().chars().count() {
            self.text.delete_char();
        }
        self.text.insert_str(text);
    }

    /// Whether the whole text is a command being typed: one word after `/`.
    pub fn is_command(&self) -> bool {
        let text = self.text();
        text.starts_with('/') && !text.contains(char::is_whitespace)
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
        // While browsing earlier messages, Up and Down at the ends move between them.
        if let Some(index) = self.recalled {
            let DataCursor(row, _) = self.text.cursor();
            let last = self.text.lines().len() - 1;
            match key.code {
                KeyCode::Up if row == 0 => {
                    return Outcome::Handled(Some(Action::Recall(index + 1)));
                }
                KeyCode::Down if row == last => {
                    return Outcome::Handled(Some(match index {
                        0 => Action::Restore(String::new()),
                        index => Action::Recall(index - 1),
                    }));
                }
                KeyCode::Up | KeyCode::Down => {}
                _ => self.recalled = None,
            }
        }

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
            Some(Bound::Editor) => Action::Editor,
            Some(Bound::PasteImage) => Action::PasteImage,
            Some(Bound::SearchHistory) => Action::SearchHistory,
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
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        let lines = text.lines().count();
        if text.chars().count() <= PASTE_CHARS && lines <= PASTE_LINES {
            self.text.insert_str(text);
            return Outcome::Handled(None);
        }

        let placeholder = format!("[Pasted text #{} +{lines} lines]", self.pastes.len() + 1);
        self.text.insert_str(&placeholder);
        self.pastes.push((placeholder, text));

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
