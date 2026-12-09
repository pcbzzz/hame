//! The completion list above the composer, for `/` commands and `@` files. It's derived from
//! what's typed, like prompts from the model: the app rebuilds it as the text changes.

use ratatui::buffer::Buffer;
use ratatui::crossterm::event::KeyEvent;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use super::{Outcome, View};
use crate::tui::action::Action;
use crate::tui::keymap::{Bound, Context, Keymap};
use crate::tui::render::{Lines, Renderable, theme};

/// Most rows shown at once; the list scrolls past them.
const ROWS: usize = 8;

#[derive(Debug, Clone, PartialEq)]
pub struct PopupItem {
    pub label: String,
    pub detail: String,
    /// Tab: replaces what's being completed.
    pub complete: Action,
    /// Enter.
    pub accept: Action,
}

#[derive(Debug, Default, PartialEq)]
pub struct Popup {
    pub items: Vec<PopupItem>,
    selected: usize,
    /// Shown when there are no items, e.g. while files are still being scanned.
    pub empty: Option<String>,
}

impl Popup {
    pub fn new(items: Vec<PopupItem>) -> Self {
        Self {
            items,
            ..Self::default()
        }
    }

    /// Takes the new items, keeping the highlighted one if it's still there.
    pub fn update(&mut self, items: Vec<PopupItem>) {
        let selected = self.items.get(self.selected).map(|i| &i.label);
        self.selected = selected
            .and_then(|label| items.iter().position(|i| &i.label == label))
            .unwrap_or(0);
        self.items = items;
    }

    fn lines(&self) -> Vec<Line<'_>> {
        if self.items.is_empty() {
            let empty = self.empty.as_deref().unwrap_or("No matches");
            return vec![Line::styled(format!("  {empty}"), theme::DIM)];
        }
        let first = self
            .selected
            .saturating_sub(ROWS - 1)
            .min(self.items.len().saturating_sub(ROWS));

        self.items
            .iter()
            .enumerate()
            .skip(first)
            .take(ROWS)
            .map(|(i, item)| {
                let (lead, style) = match i == self.selected {
                    true => ("› ", theme::BOLD),
                    false => ("  ", Default::default()),
                };
                Line::from(vec![
                    Span::raw(lead),
                    Span::styled(item.label.as_str(), style),
                    Span::styled(format!("  {}", item.detail), theme::DIM),
                ])
            })
            .collect()
    }
}

impl View for Popup {
    fn key(&mut self, key: KeyEvent, keymap: &Keymap) -> Outcome {
        let last = self.items.len().saturating_sub(1);
        let item = self.items.get(self.selected);
        match keymap.lookup(Context::Popup, key, false) {
            Some(Bound::Up) => self.selected = self.selected.saturating_sub(1),
            Some(Bound::Down) => self.selected = (self.selected + 1).min(last),
            Some(Bound::Complete) => return Outcome::Done(item.map(|i| i.complete.clone())),
            Some(Bound::Pick) if item.is_some() => {
                return Outcome::Done(item.map(|i| i.accept.clone()));
            }
            Some(Bound::Close) => return Outcome::Done(None),
            _ => return Outcome::Ignored,
        }

        Outcome::Handled(None)
    }
}

impl Renderable for Popup {
    fn render(&self, area: Rect, buf: &mut Buffer) {
        Lines(self.lines()).render(area, buf);
    }

    fn height(&self, width: u16) -> u16 {
        Lines(self.lines()).height(width)
    }
}
