//! Full-screen scrollable text: help, and later the expanded transcript and task list.

use std::cell::Cell;

use ratatui::buffer::Buffer;
use ratatui::crossterm::event::KeyEvent;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Widget, Wrap};

use super::{Outcome, View};
use crate::tui::commands::COMMANDS;
use crate::tui::keymap::{Bound, Context, Keymap};
use crate::tui::render::{Renderable, theme};

pub struct Pager {
    title: String,
    lines: Vec<Line<'static>>,
    hint: String,
    /// Rows scrolled from the top.
    top: usize,
    /// The page height and the most `top` can be, as of the last render.
    page: Cell<usize>,
    bottom: Cell<usize>,
}

impl Pager {
    pub fn new(title: impl Into<String>, lines: Vec<Line<'static>>, keymap: &Keymap) -> Self {
        let hint = format!(
            " {} scroll · {} close",
            keymap.label(Context::Pager, Bound::Down),
            keymap.label(Context::Pager, Bound::Close),
        );

        Self {
            title: title.into(),
            lines,
            hint,
            top: 0,
            page: Cell::new(10),
            bottom: Cell::new(usize::MAX),
        }
    }

    /// Opens scrolled to the end.
    pub fn at_bottom(mut self) -> Self {
        self.top = usize::MAX;
        self
    }

    /// Keys and commands, from the keymap and the command registry.
    pub fn help(keymap: &Keymap) -> Self {
        let mut lines = Vec::new();
        for (context, bindings) in keymap.help() {
            lines.push(Line::styled(context, theme::BOLD));
            for (keys, description) in bindings {
                lines.push(Line::from(vec![
                    Span::raw(format!("  {keys:<22}")),
                    Span::styled(description, theme::DIM),
                ]));
            }
            lines.push(Line::raw(""));
        }
        lines.push(Line::styled("Commands", theme::BOLD));
        for command in COMMANDS {
            let name = match command.args {
                Some(args) => format!("/{} {args}", command.name),
                None => format!("/{}", command.name),
            };
            lines.push(Line::from(vec![
                Span::raw(format!("  {name:<22}")),
                Span::styled(command.description, theme::DIM),
            ]));
        }

        Self::new("Help", lines, keymap)
    }
}

impl View for Pager {
    fn key(&mut self, key: KeyEvent, keymap: &Keymap) -> Outcome {
        let page = self.page.get();
        let top = self.top.min(self.bottom.get());
        self.top = match keymap.lookup(Context::Pager, key, false) {
            Some(Bound::Up) => top.saturating_sub(1),
            Some(Bound::Down) => top + 1,
            Some(Bound::PageUp) => top.saturating_sub(page),
            Some(Bound::PageDown) => top + page,
            Some(Bound::Close) => return Outcome::Done(None),
            _ => return Outcome::Handled(None),
        }
        .min(self.bottom.get());

        Outcome::Handled(None)
    }

    fn fullscreen(&self) -> bool {
        true
    }
}

impl Renderable for Pager {
    fn render(&self, area: Rect, buf: &mut Buffer) {
        let [title, body, hint] = area.layout(&ratatui::layout::Layout::vertical([
            ratatui::layout::Constraint::Length(1),
            ratatui::layout::Constraint::Fill(1),
            ratatui::layout::Constraint::Length(1),
        ]));
        let paragraph = Paragraph::new(self.lines.clone()).wrap(Wrap { trim: false });
        let bottom = paragraph
            .line_count(body.width)
            .saturating_sub(body.height as usize);
        self.page.set((body.height as usize).max(1));
        self.bottom.set(bottom);

        Line::styled(format!(" {} ", self.title), theme::HEADER).render(title, buf);
        paragraph
            .scroll((self.top.min(bottom) as u16, 0))
            .render(body, buf);
        Line::styled(self.hint.as_str(), theme::DIM).render(hint, buf);
    }

    fn height(&self, _width: u16) -> u16 {
        u16::MAX
    }
}
