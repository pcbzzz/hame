//! Labeled one-line fields, secret ones masked: provider setup and renaming.

use ratatui::buffer::Buffer;
use ratatui::crossterm::event::KeyEvent;
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Widget;
use ratatui_textarea::TextArea;
use unicode_width::UnicodeWidthStr;

use super::{Outcome, View};
use crate::tui::action::Action;
use crate::tui::keymap::{Bound, Context, Keymap};
use crate::tui::render::{Lines, Renderable, theme};

struct Field {
    label: String,
    text: TextArea<'static>,
}

pub struct Form {
    title: String,
    body: Vec<String>,
    fields: Vec<Field>,
    focused: usize,
    /// Builds the action from the fields' values, in order.
    submit: Box<dyn Fn(Vec<String>) -> Action>,
}

impl Form {
    pub fn new(title: impl Into<String>, submit: impl Fn(Vec<String>) -> Action + 'static) -> Self {
        Self {
            title: title.into(),
            body: Vec::new(),
            fields: Vec::new(),
            focused: 0,
            submit: Box::new(submit),
        }
    }

    pub fn body(mut self, body: &str) -> Self {
        self.body.extend(body.lines().map(str::to_string));
        self
    }

    /// Adds a field holding `value`.
    pub fn field(mut self, label: impl Into<String>, value: &str) -> Self {
        let mut text = TextArea::new(vec![value.to_string()]);
        text.move_cursor(ratatui_textarea::CursorMove::End);
        text.set_cursor_line_style(Style::new());
        text.set_cursor_style(Style::new());
        self.fields.push(Field {
            label: label.into(),
            text,
        });
        self
    }

    /// Adds a field whose text shows as dots.
    pub fn secret(mut self, label: impl Into<String>) -> Self {
        self = self.field(label, "");
        if let Some(field) = self.fields.last_mut() {
            field.text.set_mask_char('•');
        }
        self
    }

    /// The column fields start at, past the widest label.
    fn indent(&self) -> u16 {
        let widest = self
            .fields
            .iter()
            .map(|f| f.label.width())
            .max()
            .unwrap_or(0);
        widest as u16 + 4
    }

    fn header(&self) -> Vec<Line<'_>> {
        let mut lines = vec![Line::styled(format!("  {}", self.title), theme::BOLD)];
        lines.extend(
            self.body
                .iter()
                .map(|line| Line::styled(format!("  {line}"), theme::DIM)),
        );

        lines
    }
}

impl View for Form {
    fn key(&mut self, key: KeyEvent, keymap: &Keymap) -> Outcome {
        let last = self.fields.len().saturating_sub(1);
        match keymap.lookup(Context::Menu, key, false) {
            Some(Bound::Up) => self.focused = self.focused.saturating_sub(1),
            Some(Bound::Down) => self.focused = (self.focused + 1).min(last),
            Some(Bound::Pick) if self.focused < last => self.focused += 1,
            Some(Bound::Pick) => {
                let values = self
                    .fields
                    .iter()
                    .map(|f| f.text.lines().join("").trim().to_string())
                    .collect();
                return Outcome::Done(Some((self.submit)(values)));
            }
            Some(Bound::Close) => return Outcome::Done(None),
            _ => {
                if let Some(field) = self.fields.get_mut(self.focused) {
                    field.text.input(key);
                }
            }
        }

        Outcome::Handled(None)
    }

    fn paste(&mut self, text: &str) -> Outcome {
        if let Some(field) = self.fields.get_mut(self.focused) {
            field.text.insert_str(text.trim());
        }

        Outcome::Handled(None)
    }
}

impl Renderable for Form {
    fn render(&self, area: Rect, buf: &mut Buffer) {
        let header = self.header();
        let top = header.len() as u16;
        Lines(header).render(area, buf);

        let indent = self.indent();
        for (i, field) in self.fields.iter().enumerate() {
            let y = area.y + top + i as u16;
            if y >= area.bottom() {
                return;
            }
            let style = match i == self.focused {
                true => theme::BOLD,
                false => theme::DIM,
            };
            let label = Line::from(Span::styled(format!("  {}", field.label), style));
            label.render(Rect::new(area.x, y, indent, 1), buf);
            let width = area.width.saturating_sub(indent);
            (&field.text).render(Rect::new(area.x + indent, y, width, 1), buf);
        }
    }

    fn height(&self, _width: u16) -> u16 {
        (self.header().len() + self.fields.len()) as u16
    }

    fn cursor(&self, area: Rect) -> Option<Position> {
        let field = self.fields.get(self.focused)?;
        let col = field.text.screen_cursor().col;
        let (_, left) = field.text.scroll_offset();

        Some(Position {
            x: area.x + self.indent() + (col as u16).saturating_sub(left),
            y: area.y + (self.header().len() + self.focused) as u16,
        })
    }
}
